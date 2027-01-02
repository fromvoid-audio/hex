//! GPUI integration tests for controller input settings, menus, streaming guard, recording, and MPE.
use super::*;

mod routed;

#[gpui::test]
fn tuning_connects_selected_midi_without_a_track_instrument(cx: &mut gpui::TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let mut fixture =
        crate::editor::worker_ui_fixture::open_with_audition_readiness(cx, vec![], true);
    let mut visual = gpui::VisualTestContext::from_window(fixture.handle, cx);
    visual.run_until_parked();
    visual.update(|window, cx| {
        fixture.editor.update(cx, |view, cx| {
            view.recording.controller_input.all_ports = false;
            view.recording.controller_input.omni = false;
            view.set_test_audition_port();
            view.recording.controller_input.channel = 2;
            view.open_tuning(window, cx);
            view.tick_controller_input(cx);
            assert!(view.controller_target().is_none());
            assert!(
                view.settings.tuning.audition_input.is_some(),
                "selected MIDI needs a reference tone"
            );
            assert!(view.recording.computer_keyboard.input.is_none());
        });
    });
    let deadline = crate::test_wait::hang_deadline();
    let mut pcm = [[0.0; 2]; 128];
    let input = fixture.editor.read_with(&visual, |view, _| {
        view.settings.tuning.audition_input.clone().unwrap()
    });
    loop {
        fixture.backend.render(&mut pcm).unwrap();
        let (preparing, error) = fixture.editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            (
                view.settings.tuning.audition_preparing,
                view.settings.tuning.error.clone(),
            )
        });
        if !preparing {
            assert!(!input.is_cancelled(), "{error:?}");
            break;
        }
        assert!(std::time::Instant::now() < deadline);
    }
    let command = fixture
        .editor
        .update(&mut visual, |view, _| {
            let route = &view.recording.controller_input;
            assert_eq!(route.active_ports().len(), 1);
            assert!(view.settings.tuning.audition_input.is_some());
            view.tuning_controller_command()
        })
        .expect("active tuning input should connect the selected port");
    let hex_midi::Command::Connect {
        channel,
        port,
        sink,
        ..
    } = command
    else {
        panic!("expected the selected single-channel input");
    };
    assert_eq!(port.id, 1);
    assert_eq!(channel, 2);
    let agg = hex_midi::MultiPortAggregator::new(
        1,
        hex_midi::ChannelFilter::Single(channel),
        hex_midi::MachTimebase::APPLE_SILICON_24MHZ,
        sink.notes,
        sink.publish,
        sink.note,
    )
    .unwrap();
    let send = |bytes: &[u8]| {
        assert!(agg.enqueue_packet(0, 1, bytes));
        agg.drain_queued_ports();
    };
    send(&[0x91, 48, 100, 0x92, 62, 90, 67, 110]);
    fixture.backend.render(&mut pcm).unwrap();
    assert!(pcm.iter().any(|frame| frame[0] != 0.0));
    assert_eq!(input.held_keys(), [1 << 62, 1 << 3]);
    visual.run_until_parked();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("s").unwrap(),
        is_held: false,
    });
    fixture.backend.render(&mut pcm).unwrap();
    send(&[0x92, 62, 0, 0x82, 67, 64]);
    fixture.backend.render(&mut pcm).unwrap();
    assert_eq!(input.held_keys(), [1 << 62, 0]);
    send(&[0x92, 69, 100]);
    fixture.backend.render(&mut pcm).unwrap();
    visual.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("s").unwrap(),
    });
    fixture.backend.render(&mut pcm).unwrap();
    assert_eq!(input.held_keys(), [0, 1 << 5]);
    send(&[0xb2, 123, 0]);
    fixture.backend.render(&mut pcm).unwrap();
    assert_eq!(input.held_keys(), [0; 2]);
    send(&[0x92, 60, 90]);
    fixture.backend.render(&mut pcm).unwrap();
    assert_eq!(input.held_keys(), [1 << 60, 0]);
    fixture.editor.update(&mut visual, |view, _| view.stop());
    assert!(input.is_cancelled());
    send(&[0x92, 61, 110]);
    fixture.backend.render(&mut pcm).unwrap();
    assert_eq!(input.held_keys(), [0; 2]);

    // Reconnect on the next active tick. A late cancellation belongs only to the old route.
    let replacement = fixture
        .editor
        .update(&mut visual, |view, cx| {
            view.tick_controller_input(cx);
            view.settings.tuning.audition_input.clone()
        })
        .expect("Stop keeps the configured port");
    (sink.cancel)();
    assert!(!replacement.is_cancelled());
    visual.update(|window, cx| {
        fixture.editor.update(cx, |view, cx| {
            view.close_tuning(window, cx);
            assert!(view.controller_wants_live_notes());
            assert!(view.recording.controller_input.tuning_input.is_none());
        });
    });
    assert!(replacement.is_cancelled());
    fixture.finish(cx);
}

#[gpui::test]
fn audio_refresh_waits_for_held_midi_and_audible_previews_only(cx: &mut gpui::TestAppContext) {
    let fixture = crate::editor::worker_ui_fixture::open(cx, vec![]);
    let held = Arc::new(hex_midi::HeldNoteInput::default());
    let mut decoder = hex_midi::Decoder::default();
    let mut send = |packet: &[u8]| {
        hex_midi::deliver_packets(
            &mut decoder,
            0,
            Default::default(),
            [packet],
            &held,
            &|_| {},
        );
    };
    let input = Arc::new(
        hex_live_input::ComputerKeyboardInput::default()
            .with_live_notes()
            .unwrap(),
    );
    fixture.editor.update(cx, |view, _| {
        view.recording.controller_input.held_notes = Some(Arc::clone(&held));
        view.recording.computer_keyboard.input = Some(Arc::clone(&input));
        assert!(!view.live_notes_block_audio_refresh());
        send(&[0x90, 60, 100, 64, 80]);
        send(&[0x80, 60, 0]);
        assert!(view.live_notes_block_audio_refresh());
        send(&[0x80, 64, 0]);
        assert!(!view.live_notes_block_audio_refresh());

        let applied = view
            .audio_status()
            .unwrap()
            .applied_revision
            .load(std::sync::atomic::Ordering::Acquire);
        input
            .trigger_live_note_audition_on_control(&[(67, 100)], 128)
            .unwrap();
        view.recording.computer_keyboard.published_audio_revision = Some(applied + 1);
        assert!(
            !view.live_notes_block_audio_refresh(),
            "preview cannot run on a refused graph"
        );
        view.recording.computer_keyboard.published_audio_revision = Some(applied);
        assert!(view.live_notes_block_audio_refresh());
        input.cancel_live_note_audition_on_control();
        assert!(!view.live_notes_block_audio_refresh());
    });
    fixture.finish(cx);
}

#[gpui::test]
fn settings_uses_stable_port_identity_preserves_missing_choice_and_saves_explicit_selection(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::fixture;
    let (mut visual, editor, _environment, _) = fixture(cx);
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        assert!(!view.recording.controller_input.preferences.loading);
        view.recording.controller_input.preferences.value = hex_preferences::MidiInputPreferences {
            port: Some(hex_preferences::MidiInputPort {
                id: 42,
                name: "Original Name".into(),
            }),
            channel: 3,
            ..Default::default()
        };
        view.recording.controller_input.channel = 3;
        view.recording.controller_input.omni = false;
        view.recording.controller_input.all_ports = false;
        view.install_controller_selectors(
            vec![
                hex_midi::Port {
                    id: 7,
                    name: "Original Name".into(),
                },
                hex_midi::Port {
                    id: 42,
                    name: "Renamed Device".into(),
                },
            ],
            cx,
        );
        assert_eq!(
            view.recording
                .controller_input
                .selected_port
                .as_ref()
                .unwrap()
                .id,
            42
        );
        view.install_controller_selectors(
            vec![hex_midi::Port {
                id: 7,
                name: "Other Device".into(),
            }],
            cx,
        );
        assert!(view.recording.controller_input.selected_port.is_none());
        assert_eq!(
            view.recording
                .controller_input
                .preferences
                .value
                .port
                .as_ref()
                .unwrap()
                .id,
            42
        );
    });
    visual.simulate_keystrokes("cmd-,");
    crate::editor::theme_settings::click_tab(&mut visual, "settings-tab-midi");
    let panel = visual.debug_bounds("theme settings panel").unwrap();
    for id in [
        "midi-input-settings",
        "controller-input-port",
        "controller-input-channel",
    ] {
        let bounds = visual.debug_bounds(id).unwrap();
        assert!(bounds.origin.y >= panel.origin.y);
        assert!(bounds.origin.y + bounds.size.height <= panel.origin.y + panel.size.height);
    }
    editor.update(&mut visual, |view, cx| view.select_controller_port(1, cx));
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(!view.recording.controller_input.preferences.saving);
        assert!(view.recording.controller_input.preferences.error.is_none());
        let persisted = hex_preferences::load_midi_input_preferences(
            view.recording
                .controller_input
                .preferences
                .path
                .as_ref()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(persisted.channel, 3);
        let port = persisted.port.unwrap();
        assert_eq!((port.id, port.name.as_str()), (7, "Other Device"));
    });
}

#[gpui::test]
fn controller_input_menu_preserves_viewport_and_dismisses_without_editor_actions(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{Modifiers, VisualTestContext, point, size};
    let (handle, editor) = crate::editor::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(880.0), px(540.0)));
    visual.run_until_parked();
    let viewport = visual.debug_bounds("arrangement-content").unwrap();
    editor.update(&mut visual, |view, cx| {
        view.install_controller_selectors(
            vec![hex_midi::Port {
                id: 1,
                name: "a synthetic endpoint with a deliberately long display name".into(),
            }],
            cx,
        );
        // Display the longest endpoint without activating any hardware.
        view.recording
            .controller_input
            .port_selector
            .as_ref()
            .unwrap()
            .update(cx, |selector, cx| {
                selector.set_selected(1, cx).expect("synthetic port choice");
            });
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("arrangement-content").unwrap(),
        viewport
    );
    let status = visual.debug_bounds("editor-status-bar").unwrap();
    assert_eq!(status.size.height, px(22.0));
    let message = visual.debug_bounds("editor-status-message").unwrap();
    assert!(message.size.width >= px(50.0), "message={message:?}");
    let meter = visual.debug_bounds("output-meter").unwrap();
    assert!(meter.origin.x + meter.size.width <= status.origin.x + status.size.width);
    assert!(visual.debug_bounds("controller-input-panel").is_none());
    let previous_focus = visual.update(|window, cx| window.focused(cx));
    let open = |visual: &mut VisualTestContext| {
        let button = visual.debug_bounds("controller-input-menu").unwrap();
        let position = point(button.origin.x + px(10.0), button.origin.y + px(10.0));
        visual.simulate_mouse_down(position, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    };
    open(&mut visual);
    let panel = visual.debug_bounds("controller-input-panel").unwrap();
    assert_eq!(
        visual.debug_bounds("editor-status-message").unwrap(),
        message
    );
    assert_eq!(visual.debug_bounds("output-meter").unwrap(), meter);
    assert!(panel.origin.y + panel.size.height <= status.origin.y);
    for id in [
        "controller-input-refresh",
        "controller-input-port",
        "controller-input-channel",
    ] {
        let control = visual
            .debug_bounds(id)
            .expect("controller control is visible");
        assert!(control.origin.y >= panel.origin.y);
        assert!(control.origin.y + control.size.height <= panel.origin.y + panel.size.height);
        assert!(control.origin.x >= panel.origin.x);
        assert!(control.origin.x + control.size.width <= panel.origin.x + panel.size.width);
    }
    assert_eq!(
        visual.debug_bounds("arrangement-content").unwrap(),
        viewport
    );
    // The deferred selector popup remains interactive above the menu backdrop.
    let channel = visual.debug_bounds("controller-input-channel").unwrap();
    let position = point(channel.origin.x + px(10.0), channel.origin.y + px(10.0));
    visual.simulate_mouse_down(position, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("controller-input-panel").is_some());
    assert!(
        visual
            .debug_bounds("controller-input-channel-popup")
            .is_none()
    );
    visual.simulate_mouse_down(position, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let option = visual
        .debug_bounds("controller-input-channel-option-15")
        .unwrap();
    let position = point(option.origin.x + px(10.0), option.origin.y + px(9.0));
    visual.simulate_mouse_down(position, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.recording.controller_input.channel, 15);
        assert!(view.controller_input_is_open());
        assert!(
            view.recording.controller_input.handle.is_none(),
            "menu/choices do not discover hardware"
        );
    });
    let port = visual.debug_bounds("controller-input-port").unwrap();
    let position = point(port.origin.x + px(10.0), port.origin.y + px(10.0));
    visual.simulate_mouse_down(position, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let off = visual
        .debug_bounds("controller-input-port-option-0")
        .unwrap();
    let position = point(off.origin.x + px(10.0), off.origin.y + px(9.0));
    visual.simulate_mouse_down(position, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, cx| {
        assert!(view.controller_input_is_open());
        assert_eq!(
            view.recording
                .controller_input
                .port_selector
                .as_ref()
                .unwrap()
                .read(cx)
                .selected(),
            0
        );
        assert!(view.recording.controller_input.selected_port.is_none());
        assert!(view.recording.controller_input.handle.is_none());
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("controller-input-panel").is_none());
    visual.update(|window, _| {
        if let Some(focus) = &previous_focus {
            assert!(focus.is_focused(window));
        }
    });
    open(&mut visual);
    visual.simulate_mouse_down(
        point(px(5.0), px(100.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_up(
        point(px(5.0), px(100.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    assert!(visual.debug_bounds("controller-input-panel").is_none());
    editor.read_with(cx, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none())
    });
}

#[gpui::test]
fn controller_input_streaming_guard_cancels_without_discovery_or_retry(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{AppContext, Empty};
    let mut project =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
    let hex_project::Created::Track(track) = project
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "controller".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().expect("fixture instrument state"),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    let instrument = project
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let input = Arc::new(LiveExpressionInput::new(0, track, instrument));
    let bootstrap = cx.add_window(|_, _| Empty);
    let handle = *bootstrap;
    let preferences = crate::test_temp::TestTempDir::uncreated("hex-controller-input-test");
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let service = hex_session::service::Service::new(48_000, 8, 8_000_000).unwrap();
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_theme_preferences_path(
                    window,
                    cx,
                    service,
                    Err("test offline output".into()),
                    preferences.join("browser"),
                    preferences.join("recent"),
                    preferences.join("theme"),
                )
            })
        })
        .unwrap();
    editor.update(cx, |view, cx| {
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::VerifiedStreaming;
        view.recording.controller_input.input = Some(Arc::clone(&input));
        view.recording.controller_input.selected_port = Some(hex_midi::Port {
            id: 1,
            name: "synthetic".into(),
        });
        view.recording.controller_input.target = Some((0, track, instrument));
        let requests = view.worker_requests_pending;
        view.refresh_controller_inputs(cx);
        assert!(
            view.recording.controller_input.handle.is_none(),
            "streaming refusal must precede discovery/native worker lookup"
        );
        assert_eq!(
            view.error.as_deref(),
            Some("controller input is unavailable for verified streaming audio")
        );
        assert!(view.tick_controller_input(cx));
        assert!(input.is_cancelled());
        assert!(view.recording.controller_input.selected_port.is_none());
        assert_eq!(view.worker_requests_pending, requests);
        let activation = view.recording.controller_input.activation;
        assert!(!view.tick_controller_input(cx));
        assert_eq!(
            view.recording.controller_input.activation, activation,
            "refusal must not run a repeated activation/cancellation loop"
        );
    });
}

#[gpui::test]
fn midi_recording_reprepare_preserves_configured_hardware_when_replacing_cancelled_root(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, _) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::DeviceCommand::InsertInstrument {
                track: view.selected_track.unwrap(),
                state: hex_project::test_instrument_state().unwrap(),
            })
        )));
    });
    pump(&editor, &mut visual);
    for computer_enabled in [false, true] {
        editor.update(&mut visual, |view, cx| {
            let old = Arc::new(
                hex_live_input::ComputerKeyboardInput::default()
                    .with_live_notes()
                    .unwrap(),
            );
            let token = old
                .live_notes()
                .unwrap()
                .current_activation_on_control()
                .unwrap();
            view.recording.computer_keyboard.enabled = computer_enabled;
            view.recording.computer_keyboard.input = Some(Arc::clone(&old));
            view.recording.controller_input.selected_port = Some(hex_midi::Port {
                id: 42,
                name: "configured".into(),
            });
            view.recording.controller_input.note_input = Some((Arc::clone(&old), token));
            view.recording.controller_input.connected = true;
            view.reprepare_controller_for_recording();
            view.cancel_computer_keyboard();
            assert!(old.is_cancelled());
            assert!(view.recording.controller_input.note_input.is_none());
            assert!(!view.recording.controller_input.connected);
            assert_eq!(
                view.recording
                    .controller_input
                    .selected_port
                    .as_ref()
                    .unwrap()
                    .id,
                42
            );
            view.tick_controller_input(cx);
            assert_eq!(
                view.recording
                    .controller_input
                    .selected_port
                    .as_ref()
                    .unwrap()
                    .id,
                42
            );
            view.recording.controller_input.cancel();
        });
        pump(&editor, &mut visual);
    }
}

#[gpui::test]
fn mpe_settings_to_worker_activation_persists_valid_zone_rejects_invalid_and_retires_held_notes(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    use gpui::{Modifiers, point};

    let (mut visual, editor, _environment, _) = fixture(cx);
    // Start with an unsupported target (Sine) to verify visible MPE refusal before switching to Vector.
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::DeviceCommand::InsertInstrument {
                track: view.selected_track.unwrap(),
                state: hex_project::test_instrument_state().unwrap(),
            })
        )));
    });
    pump(&editor, &mut visual);

    let worker = hex_midi::Worker::start().unwrap();
    let handle = worker.handle();

    editor.update(&mut visual, |view, cx| {
        assert!(!view.controller_target_supports_mpe_pitch());
        // Start from input switched off, so no other route is being prepared.
        view.recording.controller_input.preferences.value = Default::default();
        view.recording.controller_input.all_ports = false;
        view.recording.controller_input.omni = false;
        view.recording.controller_input.ports_stale = false;
        view.recording.controller_input.handle = Some(handle.clone());
        view.install_controller_selectors(
            vec![
                hex_midi::Port {
                    id: 101,
                    name: "LinnStrument".into(),
                },
                hex_midi::Port {
                    id: 202,
                    name: "Seaboard".into(),
                },
            ],
            cx,
        );
        cx.notify();
    });
    visual.run_until_parked();

    // Open native Settings (Cmd+,) and verify MPE zone control renders inside the panel.
    visual.simulate_keystrokes("cmd-,");
    crate::editor::theme_settings::click_tab(&mut visual, "settings-tab-midi");
    let panel = visual.debug_bounds("theme settings panel").unwrap();
    let mpe_zone_bounds = visual.debug_bounds("controller-input-mpe-zone").unwrap();
    assert!(mpe_zone_bounds.origin.y >= panel.origin.y);
    assert!(
        mpe_zone_bounds.origin.y + mpe_zone_bounds.size.height
            <= panel.origin.y + panel.size.height
    );
    assert!(
        visual
            .debug_bounds("controller-input-mpe-members")
            .is_none(),
        "member-channel selector stays hidden while MPE is off"
    );

    // Select Lower Zone via rendered popup interaction!
    let zone_click = point(
        mpe_zone_bounds.origin.x + px(10.0),
        mpe_zone_bounds.origin.y + px(10.0),
    );
    visual.simulate_mouse_down(zone_click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(zone_click, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let lower_option = visual
        .debug_bounds("controller-input-mpe-zone-option-1")
        .unwrap();
    let lower_click = point(
        lower_option.origin.x + px(10.0),
        lower_option.origin.y + px(9.0),
    );
    visual.simulate_mouse_down(lower_click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(lower_click, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    // Verify unsupported Sine target refuses MPE visibly before switching track to Vector.
    editor.update(&mut visual, |view, cx| {
        let live_root = Arc::new(
            hex_live_input::ComputerKeyboardInput::default()
                .with_live_notes()
                .unwrap(),
        );
        view.recording.computer_keyboard.input = Some(Arc::clone(&live_root));
        view.recording.computer_keyboard.prepared = true;
        view.recording.computer_keyboard.target = view
            .controller_target()
            .map(|(generation, track, _)| (generation, 0, track));
        view.select_controller_port(1, cx);
        view.controller_expression_prepared();
        assert!(!view.recording.controller_input.connecting);
        assert!(
            view.error
                .as_deref()
                .is_some_and(|e| e.contains("unsupported")),
            "unsupported Sine target must visibly refuse MPE: {:?}",
            view.error
        );
        view.error = None;
    });
    pump(&editor, &mut visual);
    visual.run_until_parked();

    // Replace Sine with Vector (which supports per-note MPE pitch) and verify full activation + live range updates.
    editor.update(&mut visual, |view, _| {
        let existing = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(view.selected_track.unwrap())
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        let vector = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Instrument,
            hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
        )
        .unwrap();
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::DeviceCommand::LoadInstrument {
                track: view.selected_track.unwrap(),
                replacing: Some(existing),
                state: vector,
                device_name: "vector".into(),
            })
        )));
    });
    pump(&editor, &mut visual);

    // Member selector, bend-range selectors, and zone summary now render cleanly; select 7 member channels (index 6).
    let members_bounds = visual
        .debug_bounds("controller-input-mpe-members")
        .expect("member selector visible when Lower Zone active");
    assert!(
        visual
            .debug_bounds("controller-input-mpe-member-bend")
            .is_some()
    );
    assert!(
        visual
            .debug_bounds("controller-input-mpe-master-bend")
            .is_some()
    );
    assert!(
        visual
            .debug_bounds("controller-input-mpe-summary")
            .is_some()
    );
    let members_click = point(
        members_bounds.origin.x + px(10.0),
        members_bounds.origin.y + px(10.0),
    );
    visual.simulate_mouse_down(members_click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(members_click, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let seven_option = visual
        .debug_bounds("controller-input-mpe-members-option-6")
        .unwrap();
    let seven_click = point(
        seven_option.origin.x + px(10.0),
        seven_option.origin.y + px(9.0),
    );
    visual.simulate_mouse_down(seven_click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(seven_click, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    // Preferences persisted Lower Zone with 7 members (48 st member / 2 st master defaults) on disk.
    editor.read_with(&visual, |view, _| {
        let inst = view
            .selected_track
            .and_then(|track| view.state.as_ref()?.project.track(track)?.instrument())
            .map(|instrument| (instrument.state().type_id(), instrument.bypassed()));
        assert!(
            view.controller_target_supports_mpe_pitch(),
            "expected Vector target, got inst={inst:?} error={:?}",
            view.error
        );
        assert_eq!(
            view.recording.controller_input.mpe_zone,
            Some(hex_preferences::MidiInputMpeZone {
                kind: hex_preferences::MidiInputMpeZoneKind::Lower,
                member_channels: 7,
                member_pitch_bend_semitones: 48,
                master_pitch_bend_semitones: 2,
            })
        );
        let persisted = hex_preferences::load_midi_input_preferences(
            view.recording
                .controller_input
                .preferences
                .path
                .as_ref()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            persisted.mpe_zone,
            Some(hex_preferences::MidiInputMpeZone {
                kind: hex_preferences::MidiInputMpeZoneKind::Lower,
                member_channels: 7,
                member_pitch_bend_semitones: 48,
                master_pitch_bend_semitones: 2,
            })
        );
    });

    // Activate port 101 in MPE mode with prepared live-notes root -> real worker receives
    // ConnectMpe and answers with an explicit Connection event (synthetic port unavailable),
    // cancelling its sink cleanly rather than leaving a dangling activation.
    let (worker_held, worker_activation) = editor.update(&mut visual, |view, cx| {
        let live_root = Arc::new(
            hex_live_input::ComputerKeyboardInput::default()
                .with_live_notes()
                .unwrap(),
        );
        view.recording.computer_keyboard.input = Some(Arc::clone(&live_root));
        view.recording.computer_keyboard.prepared = true;
        view.recording.computer_keyboard.target = view
            .controller_target()
            .map(|(generation, track, _)| (generation, 0, track));
        view.select_controller_port(1, cx);
        view.controller_expression_prepared();
        assert!(view.recording.controller_input.connecting);
        let held = Arc::clone(view.recording.controller_input.held_notes.as_ref().unwrap());
        (held, view.recording.controller_input.activation)
    });
    let deadline = crate::test_wait::hang_deadline();
    let worker_reply = loop {
        match handle.try_event() {
            Ok(hex_midi::Event::Connection { activation, result })
                if activation == worker_activation =>
            {
                break result;
            }
            Ok(_) => {}
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                assert!(std::time::Instant::now() < deadline, "real worker reply");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(err) => panic!("unexpected worker channel error: {err:?}"),
        }
    };
    assert!(
        worker_reply.is_err(),
        "synthetic non-hardware port must be refused cleanly by real worker"
    );
    assert!(
        worker_held.is_cancelled(),
        "refused worker activation must cancel its held-note sink"
    );

    // Detach the hardware worker handle so stale-activation, zone-switch, and device-switch
    // retirement transitions run deterministically without racing CoreMIDI lookup.
    editor.update(&mut visual, |view, cx| {
        view.recording.controller_input.handle = None;
        view.select_controller_port(1, cx);
    });
    visual.run_until_parked();
    let (first_held, first_input, first_token, first_activation) =
        editor.update(&mut visual, |view, _| {
            let live_root = Arc::clone(view.recording.computer_keyboard.input.as_ref().unwrap());
            let token = live_root.begin_live_notes_activation_on_control().unwrap();
            let held = Arc::new(hex_midi::HeldNoteInput::default());
            view.recording.controller_input.held_notes = Some(Arc::clone(&held));
            view.recording.controller_input.note_input = Some((Arc::clone(&live_root), token));
            view.recording.controller_input.connected = true;
            (
                held,
                live_root,
                token,
                view.recording.controller_input.activation,
            )
        });

    // Stale activation reply from an older generation cannot cancel or mark the active connection.
    editor.update(&mut visual, |view, _| {
        assert_eq!(
            view.recording
                .controller_input
                .connection_event(first_activation.saturating_sub(1), Err("stale".into())),
            None
        );
        assert!(!first_held.is_cancelled());
        assert!(
            first_input
                .live_notes()
                .unwrap()
                .same_current_activation(first_token)
        );
    });

    // Live member (24 st -> index 3) & master (12 st -> index 2) pitch-bend range updates
    // must NOT cancel active held notes or live activation!
    editor.update(&mut visual, |view, cx| {
        view.select_controller_mpe_member_bend(3, cx);
    });
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        view.select_controller_mpe_master_bend(2, cx);
    });
    visual.run_until_parked();
    assert!(
        !first_held.is_cancelled(),
        "live pitch-bend range change must not cancel active held notes"
    );
    assert!(
        first_input
            .live_notes()
            .unwrap()
            .same_current_activation(first_token),
        "live pitch-bend range change must keep current live activation intact"
    );
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.recording.controller_input.mpe_zone,
            Some(hex_preferences::MidiInputMpeZone {
                kind: hex_preferences::MidiInputMpeZoneKind::Lower,
                member_channels: 7,
                member_pitch_bend_semitones: 24,
                master_pitch_bend_semitones: 12,
            })
        );
        let persisted = hex_preferences::load_midi_input_preferences(
            view.recording
                .controller_input
                .preferences
                .path
                .as_ref()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            persisted.mpe_zone,
            Some(hex_preferences::MidiInputMpeZone {
                kind: hex_preferences::MidiInputMpeZoneKind::Lower,
                member_channels: 7,
                member_pitch_bend_semitones: 24,
                master_pitch_bend_semitones: 12,
            })
        );
    });

    // Switching zone to Upper (index 2) cancels the previous activation and retires all held notes safely.
    editor.update(&mut visual, |view, cx| {
        view.select_controller_mpe_zone(2, cx);
    });
    visual.run_until_parked();
    assert!(first_held.is_cancelled());
    assert!(
        !first_input
            .live_notes()
            .unwrap()
            .same_current_activation(first_token)
    );
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.recording.controller_input.mpe_zone,
            Some(hex_preferences::MidiInputMpeZone {
                kind: hex_preferences::MidiInputMpeZoneKind::Upper,
                member_channels: 7,
                member_pitch_bend_semitones: 24,
                master_pitch_bend_semitones: 12,
            })
        );
        assert_eq!(
            view.recording
                .controller_input
                .mpe_zone_summary()
                .as_deref(),
            Some("upper zone · master ch 16 · members ch 9–15")
        );
    });

    // Device switch (port 101 -> port 202) retires held notes from port 101 and updates preferences.
    let second_held = editor.update(&mut visual, |view, cx| {
        let held = Arc::new(hex_midi::HeldNoteInput::default());
        view.recording.controller_input.held_notes = Some(Arc::clone(&held));
        view.recording.controller_input.connected = true;
        view.select_controller_port(2, cx);
        held
    });
    visual.run_until_parked();
    assert!(second_held.is_cancelled());

    // Invalid zone (member_channels: 0) is refused explicitly before sending to worker.
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        let target = view.controller_target().unwrap();
        view.recording.controller_input.handle = Some(handle.clone());
        view.recording.controller_input.target = Some(target);
        view.recording.controller_input.input = Some(Arc::new(LiveExpressionInput::new(
            target.0, target.1, target.2,
        )));
        view.recording.controller_input.held_notes =
            Some(Arc::new(hex_midi::HeldNoteInput::default()));
        view.recording.controller_input.mpe_zone = Some(hex_preferences::MidiInputMpeZone {
            kind: hex_preferences::MidiInputMpeZoneKind::Lower,
            member_channels: 0,
            member_pitch_bend_semitones: 48,
            master_pitch_bend_semitones: 2,
        });
        assert!(view.recording.controller_input.mpe_config().is_err());
        view.controller_expression_prepared();
        assert!(!view.recording.controller_input.connecting);
        assert!(view.error.is_some());
        // Turning MPE back off restores ordinary single-channel behavior cleanly.
        view.recording.controller_input.handle = None;
        view.select_controller_mpe_zone(0, cx);
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.recording.controller_input.mpe_zone, None);
        assert_eq!(view.recording.controller_input.mpe_config(), Ok(None));
        let persisted = hex_preferences::load_midi_input_preferences(
            view.recording
                .controller_input
                .preferences
                .path
                .as_ref()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(persisted.mpe_zone, None);
    });
}

#[gpui::test]
fn global_midi_activity_indicator_renders_lights_decays_and_opens_menu(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{Modifiers, VisualTestContext, point, size};
    let (handle, editor) = crate::editor::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(540.0)));
    visual.run_until_parked();

    let toolbar = visual.debug_bounds("editor-toolbar").unwrap();
    let indicator = visual
        .debug_bounds("midi-activity-indicator")
        .expect("midi activity indicator renders in toolbar");
    let cpu = visual.debug_bounds("editor-cpu-meter").unwrap();
    assert!(indicator.top() >= toolbar.top() && indicator.bottom() <= toolbar.bottom());
    assert!(indicator.right() <= cpu.left());
    assert!(visual.debug_bounds("midi-activity-led-idle").is_some());
    assert!(visual.debug_bounds("midi-activity-led-lit").is_none());

    let t0 = std::time::Instant::now();
    editor.update(&mut visual, |view, cx| {
        assert!(view.recording.controller_input.activity.observe(1, t0));
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("midi-activity-led-lit").is_some());
    assert!(visual.debug_bounds("midi-activity-led-idle").is_none());

    editor.update(&mut visual, |view, cx| {
        assert!(
            view.recording
                .controller_input
                .activity
                .observe(1, t0 + activity::MIDI_ACTIVITY_HOLD)
        );
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("midi-activity-led-idle").is_some());
    assert!(visual.debug_bounds("midi-activity-led-lit").is_none());

    // Clicking the indicator opens the controller input menu.
    assert!(visual.debug_bounds("controller-input-panel").is_none());
    let click = point(
        indicator.origin.x + indicator.size.width / 2.0,
        indicator.origin.y + indicator.size.height / 2.0,
    );
    visual.simulate_mouse_down(click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("controller-input-panel").is_some());
    editor.read_with(&visual, |view, _| {
        assert!(view.recording.controller_input.mapping.enabled);
        assert!(view.mapped_knob().is_none());
    });
    for expected in [false, true] {
        let button = visual.debug_bounds("midi-auto-map").unwrap().center();
        visual.simulate_mouse_down(button, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(button, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.recording.controller_input.mapping.enabled, expected)
        });
    }
}

#[gpui::test]
fn empty_sampler_stop_and_instrument_removal_preserve_midi_port_without_errors(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, _) = fixture(cx);
    visual.run_until_parked();

    // Select a hardware MIDI port and insert an empty Sampler (analytic-only until sample load).
    editor.update(&mut visual, |view, cx| {
        view.recording.controller_input.handle = None;
        view.install_controller_selectors(
            vec![hex_midi::Port {
                id: 77,
                name: "Test Keys".into(),
            }],
            cx,
        );
        view.select_controller_port(1, cx);
        let empty_sampler = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Instrument,
            hex_engine::DeviceTypeId::from_static("hex.instrument.sampler"),
        )
        .unwrap();
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::DeviceCommand::InsertInstrument {
                track: view.selected_track.unwrap(),
                state: empty_sampler,
            })
        )));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        view.tick_computer_keyboard();
        view.tick_controller_input(cx);
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        view.tick_computer_keyboard();
        view.tick_controller_input(cx);
    });
    pump(&editor, &mut visual);

    editor.read_with(&visual, |view, _| {
        assert!(
            view.error.is_none(),
            "empty sampler must not produce controller input error: {:?}",
            view.error
        );
        assert_eq!(
            view.recording
                .controller_input
                .selected_port
                .as_ref()
                .map(|p| p.id),
            Some(77),
            "empty sampler must not clear selected MIDI port"
        );
        assert!(view.recording.controller_input.note_only);
        assert!(view.recording.computer_keyboard.prepared);
    });

    // Pressing Stop cuts held notes without permanently suspending hardware MIDI note preparation.
    editor.update(&mut visual, |view, _| {
        view.stop_computer_keyboard();
        assert!(view.recording.computer_keyboard.suspended);
        assert!(!view.recording.computer_keyboard.prepared);
        view.tick_computer_keyboard();
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(
            view.recording.computer_keyboard.prepared,
            "hardware MIDI live notes must re-prepare cleanly after Stop"
        );
        assert_eq!(
            view.recording
                .controller_input
                .selected_port
                .as_ref()
                .map(|p| p.id),
            Some(77)
        );
    });

    // Switching to an expression-capable instrument (Vector) binds live expression cleanly.
    editor.update(&mut visual, |view, _| {
        let track = view.selected_track.unwrap();
        let existing = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        let vector = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Instrument,
            hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
        )
        .unwrap();
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::DeviceCommand::LoadInstrument {
                track,
                replacing: Some(existing),
                state: vector,
                device_name: "vector".into(),
            })
        )));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        view.tick_computer_keyboard();
        view.tick_controller_input(cx);
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(view.recording.controller_input.expression_prepared);
        assert!(!view.recording.controller_input.note_only);
        assert_eq!(
            view.recording
                .controller_input
                .selected_port
                .as_ref()
                .map(|p| p.id),
            Some(77)
        );
    });

    // Removing the instrument retires the expression lease without wiping the selected MIDI port.
    editor.update(&mut visual, |view, _| {
        let track = view.selected_track.unwrap();
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::DeviceCommand::RemoveInstrument { track })
        )));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        view.tick_computer_keyboard();
        view.tick_controller_input(cx);
    });
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert_eq!(
            view.recording
                .controller_input
                .selected_port
                .as_ref()
                .map(|p| p.id),
            Some(77),
            "removing an instrument must preserve selected MIDI port"
        );
        assert!(view.recording.controller_input.target.is_none());
    });
}

#[gpui::test]
fn window_deactivation_and_audio_root_retirement_preserve_midi_all_ports(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};

    let (mut visual, editor, _environment, _) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        let track = view.selected_track.unwrap();
        let vector = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Instrument,
            hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
        )
        .unwrap();
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::DeviceCommand::InsertInstrument {
                track,
                state: vector
            })
        )));
    });
    pump(&editor, &mut visual);

    // Select "all ports" and establish an active hardware MIDI note_input + held QWERTY key.
    let (live_root, token, held) = editor.update(&mut visual, |view, cx| {
        view.recording.controller_input.ports = vec![hex_midi::Port {
            id: 55,
            name: "keystep".into(),
        }];
        view.recording.controller_input.all_ports = true;
        view.recording.computer_keyboard.enabled = true;
        let root = Arc::new(
            hex_live_input::ComputerKeyboardInput::default()
                .with_live_notes()
                .unwrap(),
        );
        let token = root.begin_live_notes_activation_on_control().unwrap();
        let held = Arc::new(hex_midi::HeldNoteInput::default());
        let track = view.selected_track.unwrap();
        let revision = view.state.as_ref().unwrap().revision;
        view.recording.computer_keyboard.target = Some((view.project_generation, revision, track));
        view.recording.computer_keyboard.input = Some(Arc::clone(&root));
        view.recording.computer_keyboard.prepared = true;
        assert!(view.recording.computer_keyboard.key_down("a", false));
        view.publish_computer_keyboard();
        assert_ne!(root.key_word(0), Some(0));
        view.recording.controller_input.target = view.controller_target();
        view.recording.controller_input.note_input = Some((Arc::clone(&root), token));
        view.recording.controller_input.held_notes = Some(Arc::clone(&held));
        view.recording.controller_input.connected = true;
        view.recording.controller_input.expression_prepared = true;

        // 1. Window deactivation (e.g. focusing a VST3 editor window or another app)
        // must release & suspend QWERTY keys while keeping hardware MIDI live & connected.
        view.release_computer_keyboard_on_deactivate();
        assert!(view.recording.computer_keyboard.suspended);
        assert!(
            view.recording
                .computer_keyboard
                .held()
                .iter()
                .all(Option::is_none)
        );
        assert_eq!(root.key_word(0), Some(0));
        assert!(!root.is_cancelled());
        assert!(view.recording.controller_input.all_ports);
        assert!(view.recording.controller_input.connected);
        assert!(view.error.is_none());

        view.tick_controller_input(cx);
        assert!(view.recording.controller_input.all_ports);
        assert!(view.recording.controller_input.connected);
        assert!(view.error.is_none());
        (root, token, held)
    });

    // 2. Audio-graph root retirement (e.g. fresh VST3 runtime publication cancelling the old
    // keyboard root while held_notes stays uncancelled) must preserve all_ports without error.
    live_root.cancel();
    editor.update(&mut visual, |view, cx| {
        view.tick_controller_input(cx);
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(
            view.recording.controller_input.all_ports,
            "audio root retirement must not reset all_ports to off"
        );
        assert!(!view.recording.controller_input.connected);
        assert!(view.recording.controller_input.note_input.is_none());
    });

    // 3. Genuine activation cancellation (as triggered by a CoreMIDI sink fault) is
    // reported and reconnects without switching the configured input off.
    editor.update(&mut visual, |view, cx| {
        let root2 = Arc::new(
            hex_live_input::ComputerKeyboardInput::default()
                .with_live_notes()
                .unwrap(),
        );
        let token2 = root2.begin_live_notes_activation_on_control().unwrap();
        root2
            .live_notes()
            .unwrap()
            .cancel_activation(token2)
            .unwrap();
        view.recording.controller_input.target = view.controller_target();
        view.recording.controller_input.note_input = Some((root2, token2));
        view.recording.controller_input.held_notes = Some(Arc::clone(&held));
        view.recording.controller_input.connected = true;
        view.tick_controller_input(cx);
        assert!(view.error.is_some());
        assert!(view.recording.controller_input.all_ports);
        assert!(view.recording.controller_input.note_input.is_none());
        assert!(view.recording.controller_input.target.is_none());
        let _ = token;
    });
}

#[gpui::test]
fn settings_modal_selector_popup_accepts_mouse_clicks_under_modal_mouse(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{Modifiers, point};
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor) = crate::editor::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        std::sync::Arc::default(),
    );
    let mut visual = gpui::VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();

    // Open Hex Settings (`Cmd+,`), whose backdrop uses `Div::modal_mouse()`.
    visual.simulate_keystrokes("cmd-,");
    crate::editor::theme_settings::click_tab(&mut visual, "settings-tab-midi");
    assert!(visual.debug_bounds("theme settings backdrop").is_some());

    // Open the MIDI channel Selector dropdown (rendered via `gpui::deferred(...)`).
    let channel = visual
        .debug_bounds("controller-input-channel")
        .expect("channel selector must render inside Settings");
    let trigger = point(channel.origin.x + px(10.0), channel.origin.y + px(10.0));
    visual.simulate_mouse_down(trigger, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(trigger, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("controller-input-channel-popup")
            .is_some(),
        "deferred Selector popup must open inside Settings modal"
    );

    // Click option 15 inside the deferred popup; `modal_mouse` must dispatch it.
    let option = visual
        .debug_bounds("controller-input-channel-option-15")
        .expect("channel option 15 must render in deferred popup");
    let target = point(option.origin.x + px(10.0), option.origin.y + px(9.0));
    visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.recording.controller_input.channel, 15,
            "clicking a deferred Selector option inside .modal_mouse() Settings must apply"
        );
        assert!(view.settings.theme.open);
    });
}

#[gpui::test]
fn cached_child_deferred_popup_keeps_clicks_after_outer_modal_reprepaints(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{
        AnyView, AppContext, Context, Entity, InteractiveElement, IntoElement, Modifiers,
        ParentElement, Render, StyleRefinement, Styled, Window, deferred, div, point,
    };

    struct CachedDeferredChild {
        renders: usize,
        clicks: usize,
    }

    impl Render for CachedDeferredChild {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            div().size_full().child(
                deferred(
                    div()
                        .id("cached-deferred-popup")
                        .debug_selector(|| "cached-deferred-popup".to_string())
                        .absolute()
                        .left(px(40.0))
                        .top(px(40.0))
                        .w(px(120.0))
                        .h(px(40.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.clicks += 1;
                                cx.stop_propagation();
                            }),
                        ),
                )
                .with_priority(10),
            )
        }
    }

    struct OuterModalHost {
        tick: usize,
        child: Entity<CachedDeferredChild>,
    }

    impl Render for OuterModalHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let mut style = StyleRefinement::default();
            style.size.width = Some(px(200.0).into());
            style.size.height = Some(px(200.0).into());
            div().size_full().child(
                div()
                    .modal_mouse()
                    .id("outer-modal-host")
                    .size_full()
                    .child(crate::theme::text(format!("tick-{}", self.tick)))
                    .child(AnyView::from(self.child.clone()).cached(style)),
            )
        }
    }

    let child = cx.new(|_| CachedDeferredChild {
        renders: 0,
        clicks: 0,
    });
    let child_for_host = child.clone();
    let handle = cx.add_window(|_, _| OuterModalHost {
        tick: 0,
        child: child_for_host,
    });
    let mut visual = gpui::VisualTestContext::from_window(*handle, cx);
    visual.run_until_parked();

    assert_eq!(child.read_with(&visual, |c, _| c.renders), 1);

    // Re-render and re-prepaint the outer modal_mouse host while keeping the
    // cached child view clean so `Window::reuse_prepaint` replays its DeferredDraw.
    handle
        .update(&mut visual, |host, _, cx| {
            host.tick += 1;
            cx.notify();
        })
        .expect("update outer modal");
    visual.run_until_parked();
    assert_eq!(
        child.read_with(&visual, |c, _| c.renders),
        1,
        "child view must stay cached and hit Window::reuse_prepaint"
    );

    let popup = visual
        .debug_bounds("cached-deferred-popup")
        .expect("reused deferred popup must stay rendered");
    let click_at = point(popup.origin.x + px(12.0), popup.origin.y + px(12.0));
    visual.simulate_mouse_down(click_at, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click_at, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    assert_eq!(
        child.read_with(&visual, |c, _| c.clicks),
        1,
        "clicks on a cached child's deferred popup must still dispatch after outer modal_mouse re-prepaints"
    );
}

#[gpui::test]
fn nested_modal_mouse_keeps_inner_modal_topmost_and_blocks_outer_clicks(
    cx: &mut gpui::TestAppContext,
) {
    struct NestedModals {
        outer_clicks: usize,
        inner_clicks: usize,
    }

    impl Render for NestedModals {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                div()
                    .modal_mouse()
                    .id("outer-modal")
                    .debug_selector(|| "nested-outer-modal".to_string())
                    .size_full()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            this.outer_clicks += 1;
                        }),
                    )
                    .child(
                        div()
                            .modal_mouse()
                            .id("inner-modal")
                            .debug_selector(|| "nested-inner-modal".to_string())
                            .w(px(100.0))
                            .h(px(100.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, _| {
                                    this.inner_clicks += 1;
                                }),
                            ),
                    ),
            )
        }
    }

    let handle = cx.add_window(|_, _| NestedModals {
        outer_clicks: 0,
        inner_clicks: 0,
    });
    let mut visual = gpui::VisualTestContext::from_window(*handle, cx);
    visual.run_until_parked();

    let inner = visual
        .debug_bounds("nested-inner-modal")
        .expect("inner modal must render");
    let outer = visual
        .debug_bounds("nested-outer-modal")
        .expect("outer modal must render");

    // Clicking inside the inner modal hits the inner modal once (and does NOT reach outer).
    let inside_inner = gpui::point(inner.origin.x + px(20.0), inner.origin.y + px(20.0));
    visual.simulate_mouse_down(inside_inner, MouseButton::Left, gpui::Modifiers::default());
    visual.simulate_mouse_up(inside_inner, MouseButton::Left, gpui::Modifiers::default());
    visual.run_until_parked();

    // Clicking outside the inner modal (on the outer modal) is blocked by the inner modal.
    let outside_inner = gpui::point(outer.origin.x + px(150.0), outer.origin.y + px(150.0));
    visual.simulate_mouse_down(outside_inner, MouseButton::Left, gpui::Modifiers::default());
    visual.simulate_mouse_up(outside_inner, MouseButton::Left, gpui::Modifiers::default());
    visual.run_until_parked();

    let (outer_clicks, inner_clicks) = handle
        .read_with(&visual, |this, _| (this.outer_clicks, this.inner_clicks))
        .expect("read nested modals");
    assert_eq!(inner_clicks, 1, "inner modal must receive its click once");
    assert_eq!(
        outer_clicks, 0,
        "inner .modal_mouse() must remain topmost and block clicks to the outer modal"
    );
}

#[gpui::test]
fn audio_root_retirement_after_midi_worker_teardown_preserves_port_without_error(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, _) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::DeviceCommand::InsertInstrument {
                track: view.selected_track.unwrap(),
                state: hex_project::test_instrument_state().unwrap(),
            })
        )));
    });
    pump(&editor, &mut visual);

    editor.update(&mut visual, |view, cx| {
        let target = view.controller_target().expect("instrument target");
        let port = hex_midi::Port {
            id: 77,
            name: "hardware keys".into(),
        };

        // 1. Audio-graph root retirement racing with hex-midi Active::drop():
        //    root cancels note_input (not rejected), worker tears down Active
        //    (cancelling held_notes + activation) and sends Ok(false).
        let retired = Arc::new(
            hex_live_input::ComputerKeyboardInput::default()
                .with_live_notes()
                .unwrap(),
        );
        let activation = retired.begin_live_notes_activation_on_control().unwrap();
        let held = Arc::new(hex_midi::HeldNoteInput::default());
        let delivery_fault = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sink = monitoring::sink_with_capture_and_fault(
            None,
            Arc::clone(&held),
            Arc::clone(&retired),
            activation,
            None,
            Some(Arc::clone(&delivery_fault)),
        );
        view.recording.controller_input.selected_port = Some(port.clone());
        view.recording.controller_input.target = Some(target);
        view.recording.controller_input.note_input = Some((Arc::clone(&retired), activation));
        view.recording.controller_input.held_notes = Some(Arc::clone(&held));
        view.recording.controller_input.note_delivery_fault = Some(Arc::clone(&delivery_fault));
        view.recording.controller_input.connected = true;
        view.error = None;

        // Simulate audio-graph root retirement followed by hex-midi Active::drop.
        retired.cancel();
        assert!((sink.is_cancelled)());
        held.cancel();
        (sink.cancel)();
        let conn_act = view.recording.controller_input.activation;
        assert_eq!(
            view.recording
                .controller_input
                .connection_event(conn_act, Ok(false)),
            None
        );

        assert!(view.tick_controller_input(cx));
        assert!(
            view.error.is_none(),
            "audio root retirement must not report a disconnect error: {:?}",
            view.error
        );
        assert_eq!(
            view.recording
                .controller_input
                .selected_port
                .as_ref()
                .map(|p| p.id),
            Some(77),
            "configured controller port must survive audio root retirement"
        );

        // 2. Genuine note-delivery fault (InputLost / queue fault) still reports
        //    an error, then reconnects the same port after a short pause.
        let live = Arc::new(
            hex_live_input::ComputerKeyboardInput::default()
                .with_live_notes()
                .unwrap(),
        );
        let live_activation = live.begin_live_notes_activation_on_control().unwrap();
        let fault_held = Arc::new(hex_midi::HeldNoteInput::default());
        let fault_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fault_sink = monitoring::sink_with_capture_and_fault(
            None,
            Arc::clone(&fault_held),
            Arc::clone(&live),
            live_activation,
            None,
            Some(Arc::clone(&fault_flag)),
        );
        view.recording.controller_input.selected_port = Some(port);
        view.recording.controller_input.target = Some(target);
        view.recording.controller_input.note_input = Some((Arc::clone(&live), live_activation));
        view.recording.controller_input.held_notes = Some(Arc::clone(&fault_held));
        view.recording.controller_input.note_delivery_fault = Some(Arc::clone(&fault_flag));
        view.recording.controller_input.connected = true;
        view.error = None;

        (fault_sink.note)(hex_midi::TimestampedNoteEvent {
            timestamp_ns: 1,
            event: hex_midi::NoteEvent::InputLost(hex_midi::HeldNoteFault::TokenLimit),
        });
        assert!(fault_flag.load(std::sync::atomic::Ordering::Acquire));
        assert!(view.tick_controller_input(cx));
        assert_eq!(
            view.error.as_deref(),
            Some("controller note input was interrupted · reconnecting")
        );
        let route = &view.recording.controller_input;
        assert_eq!(route.selected_port.as_ref().map(|port| port.id), Some(77));
        assert!(
            route.step_faulted,
            "a step must not read a lost key as a rest"
        );
        assert!(
            !view.tick_controller_input(cx),
            "repeated faults cannot spin"
        );
        assert!(view.recording.controller_input.target.is_none());

        view.recording.controller_input.reconnect_at = Some(std::time::Instant::now());
        view.tick_controller_input(cx);
        assert_eq!(view.recording.controller_input.target, Some(target));
        let activation = view.recording.controller_input.activation;
        view.recording
            .controller_input
            .connection_event(activation, Ok(true));
        assert!(!view.recording.controller_input.step_faulted);
    });
}

#[gpui::test]
fn failed_keyboard_preparation_waits_for_a_new_audio_source(cx: &mut gpui::TestAppContext) {
    failed_keyboard_preparation(cx, false);
}

#[gpui::test]
fn keyboard_cancellation_before_the_receipt_does_not_restart_the_request(
    cx: &mut gpui::TestAppContext,
) {
    failed_keyboard_preparation(cx, true);
}

fn failed_keyboard_preparation(cx: &mut gpui::TestAppContext, cancellation_first: bool) {
    use hex_project::{TrackCommand, TrackDeviceSlot};
    use hex_session::service::Request;

    let mut fixture = crate::editor::worker_ui_fixture::open(
        cx,
        vec![
            TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }
            .into(),
        ],
    );
    let receipt = |view: &crate::editor::EditorView| {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            if let Ok(event) = view.service.try_event() {
                break event;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    };
    let failed = fixture.editor.update(cx, |view, _| {
        let track = view.state.as_ref().unwrap().project.tracks()[0].id();
        view.selected_track = Some(track);
        // A restoration can be enqueued first but still be preparing when
        // the controller connects. The project and instrument do not change.
        let gate = fixture.publication_gate.lock().unwrap();
        assert!(view.enqueue(Request::RepublishPausedPlayback));
        view.set_test_audition_port();
        assert!(!view.audio_publication_pending());
        assert!(view.tick_computer_keyboard());
        let request = view.recording.computer_keyboard.request_id;
        drop(gate);
        let change = receipt(view);
        assert!(change.error.is_none(), "{:?}", change.error);
        view.receive(change);
        assert!(view.audio_publication_pending());
        let failure = receipt(view);
        assert_eq!(failure.computer_keyboard_complete, Some(request));
        assert!(
            failure.error.is_some(),
            "unapplied switch must refuse preparation"
        );
        if cancellation_first {
            assert!(
                view.recording
                    .computer_keyboard
                    .input
                    .as_ref()
                    .unwrap()
                    .is_cancelled()
            );
            view.tick_computer_keyboard();
        }
        view.receive(failure);
        for _ in 0..8 {
            view.tick_computer_keyboard();
        }
        assert_eq!(
            view.recording.computer_keyboard.request_id, request,
            "the failed request must not repeat on every editor tick"
        );
        assert!(view.recording.computer_keyboard.input.is_none());
        assert_eq!(view.worker_requests_pending, 0);
        assert!(view.recording.controller_input.has_selected_ports());
        assert!(view.recording.computer_keyboard.hardware_retry_blocked);
        if cancellation_first {
            // Stop explicitly allows another attempt, but cannot make the
            // pending graph available until the callback has consumed it.
            view.stop_computer_keyboard();
            assert!(!view.recording.computer_keyboard.hardware_retry_blocked);
            assert!(
                !view.tick_computer_keyboard(),
                "wait for the pending publication"
            );
        }
        request
    });
    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    let input = fixture.editor.update(cx, |view, _| {
        assert!(!view.audio_publication_pending());
        assert!(view.tick_computer_keyboard());
        assert_eq!(view.recording.computer_keyboard.request_id, failed + 1);
        let recovered = receipt(view);
        assert_eq!(recovered.computer_keyboard_complete, Some(failed + 1));
        assert!(recovered.error.is_none(), "{:?}", recovered.error);
        view.receive(recovered);
        assert!(view.recording.computer_keyboard.prepared);
        assert!(!view.tick_computer_keyboard());
        assert_eq!(view.recording.computer_keyboard.request_id, failed + 1);
        view.recording.computer_keyboard.input.clone().unwrap()
    });
    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    input.set_key(0, Some((60, 100, 1))).unwrap();
    let mut pcm = [[0.0; 2]; 128];
    fixture.backend.render(&mut pcm).unwrap();
    input.set_key(0, None).unwrap();
    assert!(
        pcm.iter().flatten().any(|sample| sample.abs() > 0.001),
        "reconnected instrument should sound"
    );
    fixture.finish(cx);
}

#[gpui::test]
fn faulted_audio_stops_live_input_requests_until_recovery(cx: &mut gpui::TestAppContext) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    use std::sync::atomic::Ordering::Release;

    let (mut visual, editor, _environment, _) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::DeviceCommand::InsertInstrument {
                track: view.selected_track.unwrap(),
                state: hex_project::test_instrument_state().unwrap(),
            })
        )));
    });
    pump(&editor, &mut visual);
    let _serial = hex_audio::worker_fixture::serial_output();
    let (mut output, _backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    editor.update(&mut visual, |view, cx| {
        view.audio = Some(crate::EditorAudio {
            control: output.take_client().unwrap(),
            sample_rate: 48_000,
            label: "live input recovery".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        view.recording.controller_input.selected_port = Some(hex_midi::Port {
            id: 77,
            name: "keys".into(),
        });
        let target = view.controller_target().unwrap();
        let input = Arc::new(LiveExpressionInput::new(target.0, target.1, target.2));
        view.recording.controller_input.target = Some(target);
        view.recording.controller_input.input = Some(Arc::clone(&input));
        let pending = view.worker_requests_pending;
        let request = view.recording.computer_keyboard.request_id;
        for render_fault in [true, false] {
            let status = view.audio_status().unwrap();
            status.render_fault.store(render_fault, Release);
            status.device_fault.store(!render_fault, Release);
            for _ in 0..4 {
                view.tick_computer_keyboard();
                view.tick_controller_input(cx);
            }
            assert_eq!(view.worker_requests_pending, pending);
            assert_eq!(view.recording.computer_keyboard.request_id, request);
            assert!(view.recording.computer_keyboard.input.is_none());
            assert!(view.recording.controller_input.input.is_none());
            assert!(input.is_cancelled());
            assert!(view.recording.controller_input.has_selected_ports());
        }
        view.audio_status()
            .unwrap()
            .device_fault
            .store(false, Release);
        assert!(view.tick_computer_keyboard());
        assert_eq!(view.recording.computer_keyboard.request_id, request + 1);
        assert_eq!(view.worker_requests_pending, pending + 1);
        // If that request was already in flight when audio stopped, its
        // receipt must drain without triggering a replacement every tick.
        view.audio_status()
            .unwrap()
            .render_fault
            .store(true, Release);
        view.tick_computer_keyboard();
        assert!(view.recording.computer_keyboard.input.is_none());
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert_eq!(view.worker_requests_pending, 0);
        assert!(view.pending_requests.is_empty());
        assert!(view.recording.computer_keyboard.input.is_none());
        assert!(view.recording.controller_input.has_selected_ports());
        view.recording.controller_input.clear_selection();
        view.audio = None;
    });
}

#[gpui::test]
fn live_expression_waits_for_keyboard_audio_publication_and_device_gestures(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    use crate::editor_backend::EditorAudio;
    use hex_engine::playback::Playback;

    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    output
        .publication
        .control()
        .unwrap()
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 256,
                root_rows: 128,
                max_retained_bytes: 20_000_000,
                max_construction_peak_bytes: 20_000_000,
            },
        )
        .unwrap();
    let client = output.take_client().unwrap();

    let (mut visual, editor, _environment, _) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::DeviceCommand::InsertInstrument {
                track: view.selected_track.unwrap(),
                state: hex_project::test_instrument_state().unwrap(),
            })
        )));
    });
    pump(&editor, &mut visual);

    let service = hex_session::service::Service::new(48_000, 32, 8_000_000).unwrap();
    let deadline = crate::test_wait::hang_deadline();
    let mut receipt = loop {
        if let Ok(event) = service.try_event() {
            break event;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    };
    let (target, paired) = editor.update(&mut visual, |view, cx| {
        let port = hex_midi::Port {
            id: 91,
            name: "Synth Controller".into(),
        };
        view.install_controller_selectors(vec![port], cx);
        view.select_controller_port(1, cx);
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "live expression deferral fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        view.recording.controller_input.cancel();
        view.recording.controller_input.failed_expression_revision = None;
        view.error = None;

        let target = view.controller_target().unwrap();
        let state = view.state.clone().unwrap();
        let keys = view
            .audio
            .as_ref()
            .unwrap()
            .control
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_live_notes()
            .unwrap();
        let keyboard = &mut view.recording.computer_keyboard;
        keyboard.input = Some(Arc::new(keys));
        keyboard.target = Some((target.0, state.revision, target.1));
        keyboard.request_id = 42;
        keyboard.prepared = false;
        assert!(view.worker_owns_keyboard_publication());
        assert!(!view.tick_controller_input(cx));
        assert!(
            view.recording.controller_input.input.is_none(),
            "PrepareLiveExpression must defer while PrepareComputerKeyboard is still pending"
        );
        assert!(
            view.recording
                .controller_input
                .failed_expression_revision
                .is_none()
        );
        assert!(view.error.is_none());

        // A combined worker receipt must still wait for the output install.
        let paired = Arc::new(LiveExpressionInput::new(target.0, target.1, target.2));
        receipt.state = state;
        receipt.project_replaced = false;
        receipt.playback = None;
        receipt.computer_keyboard_complete = Some(42);
        receipt.live_expression_complete = Some(Arc::clone(&paired));
        view.receive(receipt);
        assert!(view.recording.computer_keyboard.prepared);
        assert!(!paired.is_cancelled());
        let pending_playback = Playback::new(hex_engine::Project::new(48_000, Vec::new()).unwrap());
        output
            .publication
            .control()
            .unwrap()
            .publish(pending_playback)
            .unwrap();
        assert!(view.audio_publication_pending());
        assert!(!view.tick_controller_input(cx));
        assert!(
            view.recording.controller_input.input.is_none(),
            "PrepareLiveExpression must defer while an audio publication is in flight"
        );
        assert!(
            view.recording
                .controller_input
                .failed_expression_revision
                .is_none()
        );
        (target, paired)
    });

    backend.render(&mut [[0.0; 2]; 64]).unwrap();

    editor.update(&mut visual, |view, cx| {
        assert!(!view.audio_publication_pending());
        let requests = view.worker_requests_pending;
        assert!(view.tick_controller_input(cx));
        assert_eq!(view.recording.controller_input.target, Some(target));
        assert!(view.recording.controller_input.expression_prepared);
        assert!(Arc::ptr_eq(
            view.recording.controller_input.input.as_ref().unwrap(),
            &paired
        ));
        assert_eq!(
            view.worker_requests_pending, requests,
            "no second graph install"
        );
        assert!(view.error.is_none());
        view.retire_computer_keyboard_audio();
        view.recording.controller_input.cancel();
        assert!(paired.is_cancelled());

        // With no paired lease the independent expression path still works.
        assert!(view.tick_controller_input(cx));
        assert_eq!(view.worker_requests_pending, requests + 1);
        assert!(view.recording.controller_input.input.is_some());

        // Without a reusable note root, keyboard ticks retire the controller
        // until the gesture settles. No expression lease can survive that gap.
        use hex_session::device_gesture::{GestureTarget, ParameterValue};
        view.device_panel
            .gesture
            .begin(
                view.project_generation,
                GestureTarget::TrackGain { track: target.1 },
                ParameterValue::Float(1.0),
            )
            .unwrap();
        view.tick_computer_keyboard();
        let activation = view.recording.controller_input.activation;
        let requests = view.worker_requests_pending;
        for _ in 0..2 {
            view.tick_computer_keyboard();
            view.tick_controller_input(cx);
            assert!(
                view.recording.controller_input.input.is_none(),
                "must not republish expression during a gesture"
            );
        }
        view.device_panel
            .gesture
            .finish(ParameterValue::Float(0.75))
            .unwrap();
        view.tick_controller_input(cx);
        assert!(
            view.recording.controller_input.input.is_none(),
            "must not queue the old revision behind commit"
        );
        assert_eq!(view.worker_requests_pending, requests);
        assert_eq!(view.recording.controller_input.activation, activation);
        assert!(view.recording.controller_input.has_selected_ports());
        assert!(view.device_panel.gesture_barriers.is_empty());

        view.device_panel.gesture.reset();
        assert!(view.tick_controller_input(cx));
        assert_eq!(view.recording.controller_input.target, Some(target));
        assert!(view.recording.controller_input.input.is_some());
        view.audio = None;
    });
    drop(output);
    drop(backend);
}

#[gpui::test]
fn mpe_pitch_support_follows_the_selected_instrument(cx: &mut gpui::TestAppContext) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    use hex_lattice_contract::NativeDeviceMetadata;

    let (mut visual, editor, _environment, _) = fixture(cx);
    let track = editor.read_with(&visual, |view, _| view.selected_track.unwrap());

    let cases = [
        ("sine", hex_project::test_instrument_state().unwrap(), false),
        (
            "operator",
            hex_devices::operator_state::OPERATOR_METADATA
                .default_state()
                .unwrap(),
            true,
        ),
        (
            "wavetable",
            hex_devices::wavetable::WAVETABLE_DEFINITION
                .default_state()
                .unwrap(),
            true,
        ),
        (
            "wavetable",
            hex_devices::wavetable::WAVETABLE_DEFINITION
                .default_state()
                .unwrap(),
            true,
        ),
        (
            "sampler",
            hex_devices::sampler::state::empty_state().unwrap(),
            true,
        ),
    ];

    for (label, state, expected) in cases {
        editor.update(&mut visual, |view, _| {
            let replacing = view
                .state
                .as_ref()
                .and_then(|s| s.project.track(track)?.instrument())
                .map(|instrument| instrument.id());
            assert!(view.enqueue(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::DeviceCommand::LoadInstrument {
                    track,
                    replacing,
                    state,
                    device_name: label.into(),
                })
            )));
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.controller_target_supports_mpe_pitch(),
                expected,
                "unexpected MPE pitch support for {label}"
            );
        });
    }
}

#[gpui::test]
fn cancelled_controller_preparation_does_not_block_the_next_revision(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, _) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::DeviceCommand::InsertInstrument {
                track: view.selected_track.unwrap(),
                state: hex_project::test_instrument_state().unwrap(),
            })
        )));
    });
    pump(&editor, &mut visual);
    let previous = editor.update(&mut visual, |view, _| {
        let previous = Arc::clone(view.state.as_ref().unwrap());
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::TrackCommand::RenameTrack {
                track: view.selected_track.unwrap(),
                name: "keys".into(),
            })
        )));
        previous
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        // Deliver the edit between submission and observation of the stale request.
        let current = view.state.replace(previous).unwrap();
        assert!(current.revision > view.state.as_ref().unwrap().revision);
        view.recording.controller_input.selected_port = Some(hex_midi::Port {
            id: 77,
            name: "keys".into(),
        });
        assert!(view.tick_controller_input(cx));
        let old = Arc::clone(view.recording.controller_input.input.as_ref().unwrap());
        old.cancel();
        view.state = Some(current);
        assert!(view.tick_controller_input(cx));
        view.tick_controller_input(cx);
        let fresh = view
            .recording
            .controller_input
            .input
            .as_ref()
            .expect("retry on new revision");
        assert!(!Arc::ptr_eq(&old, fresh));
        assert!(view.recording.controller_input.has_selected_ports());

        // A failure of this very revision must not spin the worker.
        fresh.cancel();
        view.tick_controller_input(cx);
        view.tick_controller_input(cx);
        assert!(view.recording.controller_input.input.is_none());
        view.recording.controller_input.clear_selection();
    });
}

#[gpui::test]
fn a_connected_keyboard_is_picked_up_without_a_restart(cx: &mut gpui::TestAppContext) {
    use crate::editor::midi_canvas::creation_tests::fixture;

    let (mut visual, editor, _environment, _) = fixture(cx);
    let worker = hex_midi::Worker::start().unwrap();
    let keyboard = hex_midi::Port {
        id: 91,
        name: "keyboard".into(),
    };
    editor.update(&mut visual, |view, cx| {
        let route = &mut view.recording.controller_input;
        route.handle = Some(worker.handle());
        route.preferences.loading = false;
        route.preferences.value.all_ports = true;
        view.install_controller_selectors(Vec::new(), cx);
        assert!(!view.recording.controller_input.has_selected_ports());
        view.install_controller_selectors(vec![keyboard.clone()], cx);
        assert_eq!(
            view.recording.controller_input.active_ports(),
            std::slice::from_ref(&keyboard)
        );

        // A take keeps its connection; the new list is read once it ends.
        view.recording.controller_input.ports_stale = true;
        view.midi_editor.recorder.set_test_preparing();
        assert!(!view.refresh_changed_controller_ports(cx));
        assert!(view.recording.controller_input.ports_stale);
        view.midi_editor.recorder = Default::default();
        assert!(view.refresh_changed_controller_ports(cx));
        // A route change while the worker answers must not lose the new list.
        view.recording.controller_input.cancel();
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let ports = editor.update(&mut visual, |view, cx| {
            view.tick_controller_input(cx);
            let route = &view.recording.controller_input;
            route
                .port_change_discovery
                .is_none()
                .then(|| route.ports.clone())
        });
        if let Some(ports) = ports {
            assert!(!ports.contains(&keyboard), "the new list was dropped");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no port list");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[gpui::test]
fn a_take_that_never_started_leaves_the_editor_usable(cx: &mut gpui::TestAppContext) {
    let mut fixture = crate::editor::worker_ui_fixture::open_feedback(cx, true, false);
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        let track = &view.state.as_ref().unwrap().project.tracks()[0];
        let (track, clip) = (track.id(), track.midi_clips()[0].id());
        view.selected_track = Some(track);
        view.selected_clip = Some(clip);
        view.audio_detail.clip_view_open = true;
        view.recording.computer_keyboard.enabled = true;
        view.toggle_track_arm(track, view.project_generation, false);
        view.toggle_midi_overdub();
        view.toggle_normal_record();
    });
    let deadline = crate::test_wait::hang_deadline();
    let mut stopped = false;
    loop {
        fixture
            .backend
            .render_direct(&mut [[0.0; 2]; 128], &mut [0.0; 256])
            .unwrap();
        let done = editor.update(cx, |view, cx| {
            view.tick(cx);
            let recorder = &view.midi_editor.recorder;
            if !stopped && recorder.capture_active_on_audio() && !recorder.preparing() {
                // The output stops before it can accept the requested take.
                view.audio
                    .as_mut()
                    .unwrap()
                    .control
                    .command(hex_engine::PlaybackCommand::Stop)
                    .unwrap();
                stopped = true;
                return false;
            }
            stopped && !view.midi_editor.recorder.capture_active_on_audio()
        });
        if done {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the take never ended");
        std::thread::yield_now();
    }
    editor.read_with(cx, |view, _| {
        assert!(!view.midi_editor.recorder.blocks_edits());
        let error = view.error.as_deref().unwrap();
        assert!(error.starts_with("midi recording did not start"), "{error}");
    });
    fixture.finish(cx);
}

#[gpui::test]
fn record_monitored_computer_keys_with_clip_audition(cx: &mut gpui::TestAppContext) {
    record_monitored_keys(cx, false, Moved::Nothing);
}

#[gpui::test]
fn record_monitored_controller_keys_with_clip_audition(cx: &mut gpui::TestAppContext) {
    record_monitored_keys(cx, true, Moved::Nothing);
}

#[gpui::test]
fn a_device_control_moves_while_computer_keys_record(cx: &mut gpui::TestAppContext) {
    record_monitored_keys(cx, false, Moved::Synth);
}

#[gpui::test]
fn a_device_control_moves_while_controller_keys_record(cx: &mut gpui::TestAppContext) {
    record_monitored_keys(cx, true, Moved::Synth);
}

#[gpui::test]
fn a_sampler_control_moves_while_computer_keys_record(cx: &mut gpui::TestAppContext) {
    record_monitored_keys(cx, false, Moved::Sampler);
}

#[gpui::test]
fn a_sampler_control_moves_while_controller_keys_record(cx: &mut gpui::TestAppContext) {
    record_monitored_keys(cx, true, Moved::Sampler);
}

#[gpui::test]
fn an_effect_control_moves_while_computer_keys_record(cx: &mut gpui::TestAppContext) {
    record_monitored_keys(cx, false, Moved::Effect);
}

/// The running graph cannot take over a graph with another delay, so the take
/// keeps playing its own and the new sound follows afterwards.
#[gpui::test]
fn a_control_that_changes_the_delay_leaves_the_take_running(cx: &mut gpui::TestAppContext) {
    record_monitored_keys(cx, false, Moved::EffectDelay);
}

/// The control moved while a note is held in the running take.
#[derive(Clone, Copy, PartialEq)]
enum Moved {
    Nothing,
    Synth,
    Sampler,
    Effect,
    EffectDelay,
}

impl Moved {
    /// The parameter of an ordinary device control, with its old and new value.
    fn parameter(
        self,
    ) -> (
        hex_lattice_contract::ParameterId,
        [hex_lattice_contract::ParameterValue; 2],
    ) {
        use hex_lattice_contract::{
            ParameterId,
            ParameterValue::{Choice, Float},
        };
        match self {
            Self::Effect => (ParameterId::from_static(1), [Float(-18.0), Float(-30.0)]),
            Self::EffectDelay => (ParameterId::from_static(13), [Choice(0), Choice(2)]),
            _ => (ParameterId::from_static(78), [Float(0.3), Float(0.6)]),
        }
    }

    fn on_effect(self) -> bool {
        matches!(self, Self::Effect | Self::EffectDelay)
    }
}

/// Replace the track's instrument with a sampler holding a short sample.
fn load_sampler(
    fixture: &mut crate::editor::worker_ui_fixture::WorkerUiFixture,
    path: &std::path::Path,
    cx: &mut gpui::TestAppContext,
) {
    use hex_session::service::{Request, SamplerLoadSlot, SamplerLoadTarget};
    crate::test_temp::write_silent_pcm16_wav(path, 4800);
    apply_before_recording(fixture, cx, |project_generation, track, revision| {
        Request::LoadFirstSampler {
            request_id: 1,
            project_generation,
            revision,
            target: SamplerLoadTarget::Track {
                track: track.id(),
                slot: SamplerLoadSlot::New(hex_project::InstrumentLoadPlacement::Replace(
                    track.instrument().unwrap().id(),
                )),
            },
            path: path.to_owned(),
            cancel: Arc::default(),
        }
    });
}

/// Apply one edit of the recording track and wait until it plays.
fn apply_before_recording(
    fixture: &mut crate::editor::worker_ui_fixture::WorkerUiFixture,
    cx: &mut gpui::TestAppContext,
    request: impl FnOnce(u64, &hex_project::Track, u64) -> hex_session::service::Request,
) {
    let deadline = crate::test_wait::hang_deadline();
    let revision = fixture.editor.update(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        let (track, revision) = (&state.project.tracks()[0], state.revision);
        let request = request(view.project_generation, track, revision);
        let track = track.id();
        view.selected_track = Some(track);
        view.device_panel.owner = Some(crate::editor::device_panel::DevicePanelOwner::Track(track));
        assert!(view.enqueue(request));
        revision
    });
    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        if fixture.editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "{} {:?}", view.status, view.error);
            let state = view.state.as_ref().unwrap();
            state.revision > revision
                && view.audio_pub.applied_project_revision == Some(state.revision)
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the edit never played"
        );
        std::thread::yield_now();
    }
}

/// Drag the sampler's gain as its knob does: values while held, then release.
fn move_sampler_gain(
    editor: &gpui::Entity<EditorView>,
    track: hex_project::TrackId,
    cx: &mut gpui::TestAppContext,
    tick: &mut impl FnMut(&mut gpui::TestAppContext),
) {
    use hex_engine::SamplerParameter::Gain;
    let device = editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        project.track(track).unwrap().instrument().unwrap().id()
    });
    for value in [0.8, 0.6, 0.5] {
        editor.update(cx, |view, _| {
            assert!(!view.device_control_pending());
            view.audition_sampler_drag(
                device,
                hex_session::service::SamplerDrag::parameter(None, Gain, value),
            );
        });
        for _ in 0..4 {
            tick(cx);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    editor.update(cx, |view, _| {
        let target = crate::editor::sampler_parameter::Target::new(
            view.project_generation,
            view.state.as_ref().unwrap().revision,
            hex_session::service::SamplerParameterOwner::Track(track),
            device,
            Gain,
        );
        view.submit_sampler_parameter(target, 0.5);
        assert!(view.sampler_parameter_pending(), "{:?}", view.error);
        view.finish_sampler_drag();
    });
    let deadline = crate::test_wait::hang_deadline();
    while editor.read_with(cx, |view, _| view.device_control_pending()) {
        assert!(
            std::time::Instant::now() < deadline,
            "the sampler control never settled"
        );
        tick(cx);
        std::thread::yield_now();
    }
}

fn record_monitored_keys(cx: &mut gpui::TestAppContext, hardware: bool, moved: Moved) {
    let mut fixture = crate::editor::worker_ui_fixture::open_feedback(cx, true, false);
    let sample = crate::test_temp::TestTempFile::new("hex-ui-record-sampler", "wav");
    if moved == Moved::Sampler {
        load_sampler(&mut fixture, sample.path(), cx);
    } else if moved.on_effect() {
        apply_before_recording(&mut fixture, cx, |_, track, _| {
            let state = hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Effect,
                hex_engine::DeviceTypeId::from_static("hex.compressor"),
            )
            .unwrap();
            hex_session::service::Request::Edit(hex_project::Command::from(
                hex_project::DeviceCommand::InsertDevice {
                    track: track.id(),
                    before: None,
                    state,
                },
            ))
        });
    }
    let editor = fixture.editor.clone();
    let track = editor.update(cx, |view, _| {
        let track = &view.state.as_ref().unwrap().project.tracks()[0];
        let clip = track.midi_clips()[0].id();
        let track = track.id();
        view.selected_track = Some(track);
        view.selected_clip = Some(clip);
        view.audio_detail.clip_view_open = true;
        view.midi_editor.audition.enabled = true;
        view.recording.computer_keyboard.enabled = !hardware;
        if hardware {
            view.recording.controller_input.handle = None;
            view.recording.controller_input.selected_port = Some(hex_midi::Port {
                id: 1,
                name: "test keyboard".into(),
            });
        }
        view.toggle_track_arm(track, view.project_generation, false);
        view.toggle_midi_overdub();
        if hardware {
            view.toggle_play();
        } else {
            view.toggle_normal_record();
        }
        track
    });
    let handle = fixture.handle;
    let mut tick = |cx: &mut gpui::TestAppContext| {
        fixture
            .backend
            .render_direct(&mut [[0.0; 2]; 128], &mut [0.0; 256])
            .unwrap();
        editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "{} {:?}", view.status, view.error);
        });
    };
    let deadline = crate::test_wait::hang_deadline();
    let sink = if hardware {
        // Simulate one acknowledged connection. Keep its original sink for the
        // entire take so a disconnect/reconnect cannot hide lost note events.
        let sink = loop {
            tick(cx);
            if let Some(sink) = editor.update(cx, |view, _| {
                assert!(std::time::Instant::now() < deadline, "{}", view.status);
                let keyboard = &view.recording.computer_keyboard;
                let controller = &mut view.recording.controller_input;
                if !keyboard.prepared || !controller.expression_prepared {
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
            }) {
                break sink;
            }
            std::thread::yield_now();
        };
        send_controller_note(&sink, 1, 58, true);
        tick(cx);
        editor.update(cx, |view, _| {
            view.toggle_normal_record();
            assert!(
                view.controller_capture_ready(),
                "Record disconnected the monitored keyboard"
            );
        });
        Some(sink)
    } else {
        None
    };
    loop {
        tick(cx);
        if editor.read_with(cx, |view, _| {
            assert!(std::time::Instant::now() < deadline, "{}", view.status);
            if view.midi_editor.recorder.preparing() {
                assert!(
                    view.recording.computer_keyboard.input.is_some(),
                    "record never prepared the keyboard"
                );
            }
            view.live_midi_recording_preview_for_track(track).is_some()
        }) {
            break;
        }
        std::thread::yield_now();
    }
    if let Some(sink) = &sink {
        send_controller_note(sink, 2, 58, false);
    }
    tick(cx);
    let key = gpui::Keystroke::parse("e").unwrap();
    if let Some(sink) = &sink {
        send_controller_note(sink, 3, 63, true);
    } else {
        gpui::VisualTestContext::from_window(handle, cx).simulate_event(gpui::KeyDownEvent {
            keystroke: key.clone(),
            is_held: false,
        });
    }
    for _ in 0..4 {
        tick(cx);
    }
    let (parameter, [before, value]) = moved.parameter();
    if moved == Moved::Sampler {
        move_sampler_gain(&editor, track, cx, &mut tick);
    }
    if !matches!(moved, Moved::Nothing | Moved::Sampler) {
        use hex_session::device_gesture::GestureTarget;
        editor.update(cx, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            let track = project.track(track).unwrap();
            let device = if moved.on_effect() {
                track.devices()[0].id()
            } else {
                track.instrument().unwrap().id()
            };
            view.begin_device_gesture(GestureTarget::DeviceParameter { device, parameter }, before)
                .unwrap();
            view.change_device_gesture(value).unwrap();
        });
        for _ in 0..8 {
            tick(cx);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        editor.update(cx, |view, _| view.finish_device_gesture(value).unwrap());
        while editor.read_with(cx, |view, _| view.device_gesture_pending()) {
            assert!(
                std::time::Instant::now() < deadline,
                "the control never settled"
            );
            tick(cx);
            std::thread::yield_now();
        }
    }
    if let Some(sink) = &sink {
        send_controller_note(sink, 4, 63, false);
    } else {
        gpui::VisualTestContext::from_window(handle, cx)
            .simulate_event(gpui::KeyUpEvent { keystroke: key });
    }
    tick(cx);
    editor.update(cx, |view, _| {
        let preview = view.live_midi_recording_preview_for_track(track).unwrap();
        let notes: Vec<_> = preview.notes().collect();
        assert_eq!(notes.len(), 1);
        let (start, end, pitch, held) = notes[0];
        assert_eq!((pitch, held), (63, false));
        assert!(end - start >= 512 && (moved != Moved::Nothing || end - start == 512));
        view.toggle_normal_record();
    });
    loop {
        tick(cx);
        if editor.read_with(cx, |view, _| {
            assert!(std::time::Instant::now() < deadline, "{}", view.status);
            !view.midi_editor.recorder.blocks_edits()
        }) {
            break;
        }
        std::thread::yield_now();
    }
    editor.read_with(cx, |view, _| {
        let track = view.state.as_ref().unwrap().project.track(track).unwrap();
        let notes: Vec<_> = track
            .midi_clips()
            .iter()
            .flat_map(|clip| clip.notes())
            .map(|note| (note.pitch(), note.velocity()))
            .collect();
        assert_eq!(notes.len(), 2);
        assert!(notes.contains(&(60, 100)));
        assert!(notes.contains(&(63, 100)));
        let recorded = track.instrument().unwrap().state();
        if moved == Moved::Sampler {
            let gain = hex_engine::sampler_parameter_value_on_control(
                hex_engine::SamplerParameter::Gain,
                recorded,
            );
            assert_eq!(gain.unwrap(), 0.5);
        } else {
            let (class, state) = if moved.on_effect() {
                (
                    hex_engine::NativeDeviceClass::Effect,
                    track.devices()[0].state(),
                )
            } else {
                (hex_engine::NativeDeviceClass::Instrument, recorded)
            };
            let current =
                hex_engine::native_device_parameter_for_class(class, state, parameter).unwrap();
            assert_eq!(current == value, moved != Moved::Nothing);
        }
        // Automation record is off, so moving the control only sets its value.
        assert!(!view.state.as_ref().unwrap().project.has_device_automation());
    });
    let settled = |view: &EditorView| {
        view.audio_pub.applied_project_revision == view.state.as_ref().map(|state| state.revision)
    };
    while !editor.read_with(cx, |view, _| settled(view)) {
        assert!(
            std::time::Instant::now() < deadline,
            "the sound never followed the project"
        );
        tick(cx);
        std::thread::yield_now();
    }
    if moved != Moved::Nothing {
        // The take is one undo step, on top of the control's own.
        editor.update(cx, |view, _| {
            assert!(view.enqueue(hex_session::service::Request::Undo));
        });
        while editor.read_with(cx, |view, _| view.edit_pending()) {
            assert!(std::time::Instant::now() < deadline, "undo never finished");
            tick(cx);
            std::thread::yield_now();
        }
        editor.read_with(cx, |view, _| {
            let track = view.state.as_ref().unwrap().project.track(track).unwrap();
            let notes = track.midi_clips().iter().flat_map(|clip| clip.notes());
            assert_eq!(notes.count(), 1);
            if moved == Moved::Synth {
                let current = hex_engine::native_device_parameter_for_class(
                    hex_engine::NativeDeviceClass::Instrument,
                    track.instrument().unwrap().state(),
                    parameter,
                );
                assert_eq!(current.unwrap(), value);
            }
        });
    }
    fixture.finish(cx);
}

fn send_controller_note(sink: &hex_midi::Sink, timestamp_ns: u64, pitch: u8, pressed: bool) {
    let event = if pressed {
        hex_midi::NoteEvent::On {
            channel: 0,
            pitch,
            velocity: 100,
        }
    } else {
        hex_midi::NoteEvent::Off {
            channel: 0,
            pitch,
            velocity: 0,
        }
    };
    (sink.note)(hex_midi::TimestampedNoteEvent {
        timestamp_ns,
        event,
    });
}

#[gpui::test]
fn computer_keyboard_toggle_preserves_the_active_midi_take(cx: &mut gpui::TestAppContext) {
    record_typed_notes(cx, Typing::ToggleDuringNote);
}

#[gpui::test]
fn computer_keyboard_follows_record_before_arm_and_restores_shortcuts(
    cx: &mut gpui::TestAppContext,
) {
    record_typed_notes(cx, Typing::Automatic);
}

#[gpui::test]
fn computer_keyboard_can_join_after_recording_prepares_without_typing(
    cx: &mut gpui::TestAppContext,
) {
    record_typed_notes(cx, Typing::JoinAfterPreparation);
}

#[gpui::test]
fn transport_loop_switches_while_typing_one_midi_take(cx: &mut gpui::TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    record_typed_notes(cx, Typing::Loop);
}

#[gpui::test]
fn browser_effect_keeps_a_held_note_and_the_recorded_release(cx: &mut gpui::TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    record_typed_notes(cx, Typing::Insert);
}

#[gpui::test]
fn browser_effect_at_stop_keeps_the_recorded_notes(cx: &mut gpui::TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    record_typed_notes(cx, Typing::StopDuringInsert);
}

enum Typing {
    Insert,
    StopDuringInsert,
    Loop,
    Automatic,
    ToggleDuringNote,
    JoinAfterPreparation,
}

fn record_typed_notes(cx: &mut gpui::TestAppContext, typing: Typing) {
    use hex_project::{TrackCommand, TrackDeviceSlot};
    let mut fixture =
        crate::editor::worker_ui_fixture::open_with_setup(cx, false, true, None, false, |edit| {
            if matches!(typing, Typing::Loop) {
                edit(
                    TrackCommand::SetLoopRegion {
                        start: 0,
                        end: 480_000,
                        enabled: true,
                    }
                    .into(),
                );
            }
            edit(
                TrackCommand::InsertTrackWithDevice {
                    name: "keys".into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Instrument,
                    state: hex_engine::default_native_device_state_for_class(
                        hex_engine::NativeDeviceClass::Instrument,
                        hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
                    )
                    .unwrap(),
                }
                .into(),
            );
        });
    let editor = fixture.editor.clone();
    let handle = fixture.handle;
    let key = |cx: &mut gpui::TestAppContext, name: &str, down: bool| {
        let keystroke = gpui::Keystroke::parse(name).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(handle, cx);
        if down {
            visual.simulate_event(gpui::KeyDownEvent {
                keystroke,
                is_held: false,
            });
        } else {
            visual.simulate_event(gpui::KeyUpEvent { keystroke });
        }
    };
    let deadline = crate::test_wait::hang_deadline();
    let mut tick = |cx: &mut gpui::TestAppContext| {
        let mut output = [[0.0; 2]; 128];
        fixture
            .backend
            .render_direct(&mut output, &mut [0.0; 256])
            .unwrap();
        editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "{} {:?}", view.status, view.error);
            assert!(std::time::Instant::now() < deadline, "{}", view.status);
        });
        std::thread::yield_now();
        output.iter().flatten().any(|sample| sample.abs() > 0.0001)
    };
    let track = editor.update(cx, |view, _| {
        let track = view.state.as_ref().unwrap().project.tracks()[0].id();
        view.selected_track = Some(track);
        view.set_input_quantization(hex_project::InputQuantization::Off);
        view.recording.mode.set_midi_record(true);
        view.recording.mode.set_automation_record(false);
        view.recording.computer_keyboard.enabled = matches!(typing, Typing::ToggleDuringNote);
        view.toggle_play();
        track
    });
    while !editor.read_with(cx, |view, _| {
        view.audio_status()
            .unwrap()
            .playing
            .load(std::sync::atomic::Ordering::Acquire)
    }) {
        tick(cx);
    }
    editor.update(cx, |view, _| {
        view.toggle_normal_record();
        view.toggle_track_arm(track, view.project_generation, false);
    });
    if matches!(typing, Typing::JoinAfterPreparation) {
        while !editor.read_with(cx, |view, _| view.midi_editor.recorder.preparing()) {
            tick(cx);
        }
        key(cx, "m", true);
        key(cx, "m", false);
        assert!(editor.read_with(cx, |view, _| !view.recording.computer_keyboard.enabled));
    }
    while !editor.read_with(cx, |view, _| {
        view.live_midi_recording_preview_for_track(track).is_some()
    }) {
        tick(cx);
    }
    let input = editor.read_with(cx, |view, _| {
        view.recording.computer_keyboard.input.clone().unwrap()
    });
    if matches!(typing, Typing::JoinAfterPreparation) {
        key(cx, "m", true);
        key(cx, "m", false);
    }
    key(cx, "e", true);
    let mut heard = false;
    for _ in 0..4 {
        heard |= tick(cx);
    }
    assert!(heard, "note must be audible during recording");
    let insert = |view: &mut EditorView, cx: &gpui::App| {
        let request = view
            .browser_device_append_request(
                track,
                hex_engine::NativeDeviceClass::Effect,
                hex_engine::DeviceTypeId::from_static("hex.utility"),
                cx,
            )
            .expect("browser effect should be an eligible drop during capture");
        assert!(view.enqueue_catalog_device(request), "{:?}", view.error);
    };
    let mut held_frames = 512;
    if matches!(typing, Typing::Insert) {
        let before = editor.update(cx, |view, cx| {
            assert!(!view.enqueue(hex_session::service::Request::Edit(
                TrackCommand::ClearLoopRegion.into()
            )));
            assert!(view.error.take().is_some());
            assert!(
                view.browser_device_append_request(
                    track,
                    hex_engine::NativeDeviceClass::Instrument,
                    hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
                    cx,
                )
                .is_err()
            );
            let before = view.audio_status().unwrap().recording_source().unwrap();
            insert(view, cx);
            before
        });
        loop {
            assert!(tick(cx), "held note went silent during insertion");
            held_frames += 128;
            if editor.read_with(cx, |view, _| {
                let state = view.state.as_ref().unwrap();
                let current = view.audio_status().unwrap().recording_source().unwrap();
                assert_eq!(current.output_identity, before.output_identity);
                assert!(view.live_midi_recording_preview_for_track(track).is_some());
                current.audio_revision > before.audio_revision
                    && current.context.editor_revision == state.revision
                    && state.project.track(track).unwrap().devices().len() == 1
                    && view.worker_requests_pending == 0
            }) {
                break;
            }
        }
        assert!(!input.is_cancelled());
    }
    if matches!(typing, Typing::Loop) {
        editor.update(cx, |view, _| {
            assert!(!view.enqueue(hex_session::service::Request::Edit(
                TrackCommand::ClearLoopRegion.into()
            )));
            assert!(view.error.take().is_some());
        });
        for (index, enabled) in [false, true, false].into_iter().enumerate() {
            {
                let mut visual = gpui::VisualTestContext::from_window(handle, cx);
                if index == 1 {
                    visual.simulate_keystrokes("secondary-l");
                } else {
                    let button = visual
                        .debug_bounds("transport-loop-toggle")
                        .unwrap()
                        .center();
                    visual.simulate_click(button, gpui::Modifiers::default());
                }
            }
            loop {
                tick(cx);
                held_frames += 128;
                if editor.read_with(cx, |view, _| {
                    let state = view.state.as_ref().unwrap();
                    let region = state.project.loop_region().unwrap();
                    assert!(
                        region.enabled() == enabled || view.worker_requests_pending != 0,
                        "loop switch {index} was lost: {}",
                        view.status
                    );
                    assert_eq!((region.start(), region.end()), (0, 480_000));
                    region.enabled() == enabled
                        && view.worker_requests_pending == 0
                        && view
                            .audio_status()
                            .unwrap()
                            .recording_source()
                            .is_some_and(|source| source.context.editor_revision == state.revision)
                }) {
                    break;
                }
            }
            assert!(!input.is_cancelled());
        }
    }
    if matches!(typing, Typing::ToggleDuringNote) {
        key(cx, "m", true);
        key(cx, "m", false);
        key(cx, "e", false);
        tick(cx);
        assert!(
            !input.is_cancelled(),
            "turning off typing must not cancel the MIDI recorder's input"
        );
        key(cx, "m", true);
        key(cx, "m", false);
    } else {
        key(cx, "e", false);
        tick(cx);
    }
    key(cx, "d", true);
    for _ in 0..4 {
        tick(cx);
    }
    key(cx, "d", false);
    tick(cx);
    editor.update(cx, |view, cx| {
        let notes: Vec<_> = view
            .live_midi_recording_preview_for_track(track)
            .unwrap()
            .notes()
            .collect();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert_eq!((notes[0].2, notes[1].2), (63, 64));
        for (start, end, pitch, held) in notes {
            assert!(!held);
            assert_eq!(end - start, if pitch == 63 { held_frames } else { 512 });
        }
        if matches!(typing, Typing::StopDuringInsert) {
            insert(view, cx);
        }
        view.stop();
    });
    while editor.read_with(cx, |view, _| view.midi_editor.recorder.blocks_edits()) {
        tick(cx);
    }
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.recording.computer_keyboard.enabled,
            matches!(
                typing,
                Typing::ToggleDuringNote | Typing::JoinAfterPreparation
            )
        );
        let track = view.state.as_ref().unwrap().project.track(track).unwrap();
        let notes: Vec<_> = track
            .midi_clips()
            .iter()
            .flat_map(|clip| clip.notes())
            .map(|n| n.pitch())
            .collect();
        assert_eq!(notes, [63, 64]);
        if matches!(typing, Typing::Insert | Typing::StopDuringInsert) {
            assert_eq!(track.devices().len(), 1);
            let saved = track.midi_clips()[0].notes();
            let tempo = view.state.as_ref().unwrap().project.tempo_map();
            assert_eq!(
                tempo.beat_to_frame(saved[0].duration()).unwrap(),
                held_frames
            );
            assert_eq!(tempo.beat_to_frame(saved[1].duration()).unwrap(), 512);
        }
    });
    if matches!(typing, Typing::Loop) {
        editor.update(cx, |view, _| {
            assert!(view.enqueue(hex_session::service::Request::Undo));
        });
        while editor.read_with(cx, |view, _| {
            !view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .midi_clips()
                .is_empty()
        }) {
            tick(cx);
        }
        assert!(!editor.read_with(cx, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .loop_region()
                .unwrap()
                .enabled()
        }));
    }
    fixture.finish(cx);
}
