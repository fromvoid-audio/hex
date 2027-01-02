use super::super::super::{
    EditorView, bind_editor_keys, browser::BrowserSection, playback_subviews::EditorWindowRoot,
};
use gpui::{AppContext as _, Modifiers, MouseButton, TestAppContext, VisualTestContext, px, size};
use hex_engine::NativeDeviceClass;
use hex_project::{Command, Created, DeviceCommand, TrackCommand, TrackId};
use hex_session::service::{Request, Service};

fn recv(service: &Service) -> hex_session::service::Event {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        if let Ok(event) = service.try_event() {
            assert!(event.error.is_none(), "{:?}", event.error);
            return event;
        }
        assert!(std::time::Instant::now() < deadline, "service timeout");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

fn flush(editor: &gpui::Entity<EditorView>, visual: &mut VisualTestContext) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let done = editor.update(&mut *visual, |view, cx| {
            if view.tick(cx) {
                cx.notify();
            }
            view.worker_requests_pending == 0 && view.pending_requests.is_empty()
        });
        if done {
            visual.run_until_parked();
            return;
        }
        assert!(std::time::Instant::now() < deadline, "editor flush timeout");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

fn wait_for_muted(
    editor: &gpui::Entity<EditorView>,
    visual: &mut VisualTestContext,
    track: TrackId,
    expected: bool,
) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let matched = editor.update(&mut *visual, |view, cx| {
            if view.tick(cx) {
                cx.notify();
            }
            assert!(view.error.is_none(), "{:?}", view.error);
            view.state
                .as_ref()
                .and_then(|state| state.project.track(track))
                .is_some_and(|t| t.muted() == expected)
        });
        if matched {
            visual.run_until_parked();
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for track muted={expected}"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

fn open_hosted_device_window(
    cx: &mut TestAppContext,
    device_type: hex_lattice_contract::DeviceTypeId,
) -> (
    gpui::AnyWindowHandle,
    gpui::Entity<EditorView>,
    TrackId,
    hex_project::DeviceId,
) {
    cx.update(bind_editor_keys);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    recv(&service);
    service
        .submit(Request::Edit(Command::from(TrackCommand::AddTrack {
            name: "synth".into(),
        })))
        .unwrap();
    let event = recv(&service);
    let Created::Track(track) = event.created.expect("track created") else {
        panic!("expected created track");
    };
    service
        .submit(Request::Edit(Command::from(DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state_for_class(
                NativeDeviceClass::Effect,
                device_type,
            )
            .unwrap(),
        })))
        .unwrap();
    let event = recv(&service);
    let Created::Device(device) = event.created.expect("device created") else {
        panic!("expected created device");
    };
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.activate_window();
            let editor = cx.new(|cx| EditorView::new(window, cx, service, Err("offline".into())));
            editor.update(cx, |view, cx| {
                view.state = Some(event.state);
                view.selected_track = Some(track);
                view.audio_detail.clip_view_open = true;
                view.device_panel.active = true;
                view.focus.focus(window);
                cx.notify();
            });
            let hosted = editor.clone();
            window.replace_root(cx, |_, cx| EditorWindowRoot::new(hosted, cx));
            editor
        })
        .unwrap();
    (handle, editor, track, device)
}

#[gpui::test]
fn backslash_mutes_during_knob_focus_mid_drag_and_numeric_entry_without_breaking_edits(
    cx: &mut TestAppContext,
) {
    let (handle, editor, track, device) =
        open_hosted_device_window(cx, hex_devices::utility::UTILITY_TYPE_ID);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1600.0), px(720.0)));
    visual.run_until_parked();

    let balance_param = hex_lattice_contract::ParameterId::from_static(2);
    let balance_value = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            let state = view
                .state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state();
            let metadata =
                hex_engine::native_device_view_for_class(NativeDeviceClass::Effect, state).unwrap();
            let hex_lattice_contract::ParameterValue::Float(value) = metadata
                .parameters
                .iter()
                .find(|param| param.descriptor.id == balance_param)
                .unwrap()
                .value
            else {
                panic!("expected float balance parameter");
            };
            f64::from(value)
        })
    };

    // 1. Focused device knob (idle): `\` toggles mute on and off while keeping knob focus.
    let knob = visual
        .debug_bounds(Box::leak(
            format!("device-{}-parameter-2-knob", device.value()).into_boxed_str(),
        ))
        .expect("balance knob");
    visual.simulate_click(knob.center(), Modifiers::default());
    visual.run_until_parked();
    visual.update(|window, _| {
        assert!(
            window
                .context_stack()
                .iter()
                .any(|ctx| ctx.contains("hex_numeric_control")),
            "clicking knob must focus hex_numeric_control"
        );
    });
    visual.simulate_keystrokes("\\");
    wait_for_muted(&editor, &mut visual, track, true);
    // Hardware key repeat (`is_held: true`) and modified combos must not toggle mute.
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("\\").unwrap(),
        is_held: true,
    });
    for modified in ["cmd-\\", "alt-\\", "shift-\\"] {
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(modified).unwrap(),
            is_held: false,
        });
    }
    flush(&editor, &mut visual);
    assert!(editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .muted()
    }));
    visual.simulate_keystrokes("\\");
    wait_for_muted(&editor, &mut visual, track, false);

    // 2. Actively dragging a device knob: `\` mutes and unmutes mid-drag without
    //    interrupting the live parameter gesture, and releasing commits the drag.
    let start = knob.center();
    let mid = gpui::point(start.x, start.y - px(30.0));
    let end = gpui::point(start.x, start.y - px(60.0));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(mid, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(editor.read_with(&visual, |view, _| {
        view.device_panel.gesture.snapshot().is_some()
    }));

    visual.simulate_keystrokes("\\");
    wait_for_muted(&editor, &mut visual, track, true);
    assert!(
        editor.read_with(&visual, |view, _| {
            view.device_panel.gesture.snapshot().is_some()
        }),
        "muting with `\\` mid-drag must keep the active parameter gesture alive"
    );

    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("\\");
    wait_for_muted(&editor, &mut visual, track, false);

    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    flush(&editor, &mut visual);
    assert!(
        balance_value(&visual) > 0.0,
        "dragged balance parameter must still commit after mid-drag `\\` mute toggles"
    );

    // 3. Inline numeric text entry on a device parameter: `\` mutes/unmutes without
    //    inserting `\` into the numeric draft, so pressing Enter still commits cleanly.
    let field = visual
        .debug_bounds(Box::leak(
            format!("device-{}-parameter-2-value", device.value()).into_boxed_str(),
        ))
        .expect("balance value field");
    visual.simulate_click(field.center(), Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("-25");
    visual.run_until_parked();
    visual.simulate_keystrokes("\\");
    wait_for_muted(&editor, &mut visual, track, true);
    editor.read_with(&visual, |view, cx| {
        assert!(
            view.device_panel.has_pending_text_edit(cx),
            "numeric draft must stay active after pressing `\\`"
        );
    });
    // If `\` had been typed into the numeric field ("-25\\"), Enter would fail validation
    // instead of committing the negative balance.
    visual.simulate_keystrokes("enter");
    flush(&editor, &mut visual);
    editor.read_with(&visual, |view, cx| {
        assert!(
            !view.device_panel.has_pending_text_edit(cx),
            "numeric draft must commit cleanly without `\\` corruption"
        );
    });
    assert!(
        balance_value(&visual) < 0.0,
        "committed numeric entry must be negative after `\\` mute toggle, got {}",
        balance_value(&visual)
    );
}

#[gpui::test]
fn backslash_mutes_from_sibling_eq_graph_browser_and_unmounted_focus_and_yields_to_text_and_modals(
    cx: &mut TestAppContext,
) {
    let (handle, editor, track, device) =
        open_hosted_device_window(cx, hex_devices::eq::EQ_TYPE_ID);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1600.0), px(720.0)));
    visual.run_until_parked();

    // 1. Sibling-mounted EQ ResponseGraph inside DeviceOverlaysView: `\` toggles mute.
    let graph = visual
        .debug_bounds(Box::leak(
            format!("eq-response-{}", device.value()).into_boxed_str(),
        ))
        .expect("eq response graph bounds");
    visual.simulate_click(graph.center(), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("\\");
    wait_for_muted(&editor, &mut visual, track, true);
    visual.simulate_keystrokes("\\");
    wait_for_muted(&editor, &mut visual, track, false);

    // 2. Browser results focus (`hex_browser`): `\` toggles mute.
    editor.update(&mut visual, |view, cx| {
        view.browser.open = true;
        view.browser.section = BrowserSection::Instruments;
        cx.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| view.browser_next(window, cx));
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert_eq!(
            editor.read(cx).browser_key_context(window, cx),
            "hex_browser"
        );
    });
    visual.simulate_keystrokes("\\");
    wait_for_muted(&editor, &mut visual, track, true);

    // 3. Browser search (`hex_browser_search` / `hex_text_input`): `\` types into search
    //    and does not toggle mute.
    let search = visual.debug_bounds("browser-search").unwrap().center();
    visual.simulate_click(search, Modifiers::default());
    visual.simulate_keystrokes("\\");
    flush(&editor, &mut visual);
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser.search.read(cx).text(), "\\");
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .muted(),
            "typing `\\` in browser search must not unmute the track"
        );
    });

    // 4. Unmounted / cleared focus: `intercept_keystrokes` recovers and toggles mute.
    visual.update(|window, _| window.blur());
    visual.run_until_parked();
    visual.simulate_keystrokes("\\");
    wait_for_muted(&editor, &mut visual, track, false);

    // 5. Strict blocking modal (`missing_media`): `\` must not toggle mute.
    let mute_event = gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("\\").unwrap(),
        is_held: false,
    };
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            let focus = cx.focus_handle();
            view.settings.missing_media =
                Some(super::super::super::missing_media::Panel::test_panel(
                    view.project_generation,
                    focus,
                ));
            assert!(
                !view.handle_mute_key_down(&mute_event, window, cx),
                "`\\` must not toggle mute behind missing-media modal"
            );
            view.settings.missing_media = None;
        });
    });
}

fn wait_for_soloed(
    editor: &gpui::Entity<EditorView>,
    visual: &mut VisualTestContext,
    track: TrackId,
    expected: bool,
) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let matched = editor.update(&mut *visual, |view, cx| {
            if view.tick(cx) {
                cx.notify();
            }
            assert!(view.error.is_none(), "{:?}", view.error);
            view.state
                .as_ref()
                .and_then(|state| state.project.track(track))
                .is_some_and(|t| t.soloed() == expected)
        });
        if matched {
            visual.run_until_parked();
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for track soloed={expected}"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[gpui::test]
fn s_solos_during_knob_focus_and_mid_drag_and_yields_to_numeric_text_entry(
    cx: &mut TestAppContext,
) {
    let (handle, editor, track, device) =
        open_hosted_device_window(cx, hex_devices::utility::UTILITY_TYPE_ID);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1600.0), px(720.0)));
    visual.run_until_parked();

    let balance_param = hex_lattice_contract::ParameterId::from_static(2);
    let balance_value = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            let state = view
                .state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state();
            let metadata =
                hex_engine::native_device_view_for_class(NativeDeviceClass::Effect, state).unwrap();
            let hex_lattice_contract::ParameterValue::Float(value) = metadata
                .parameters
                .iter()
                .find(|param| param.descriptor.id == balance_param)
                .unwrap()
                .value
            else {
                panic!("expected float balance parameter");
            };
            f64::from(value)
        })
    };

    // 1. Focused device knob (idle): `s` toggles solo on and off while keeping knob focus.
    let knob = visual
        .debug_bounds(Box::leak(
            format!("device-{}-parameter-2-knob", device.value()).into_boxed_str(),
        ))
        .expect("balance knob");
    visual.simulate_click(knob.center(), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("s");
    wait_for_soloed(&editor, &mut visual, track, true);
    // Hardware key repeat (`is_held: true`) and unrelated modified combos (`ctrl-s`) must not toggle solo.
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("s").unwrap(),
        is_held: true,
    });
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("ctrl-s").unwrap(),
        is_held: false,
    });
    flush(&editor, &mut visual);
    assert!(editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .soloed()
    }));
    // `alt-s` clears active solo even while a device knob is focused.
    visual.simulate_keystrokes("alt-s");
    wait_for_soloed(&editor, &mut visual, track, false);

    // 2. Actively dragging a device knob: `s` solos and unsolos mid-drag without
    //    interrupting the live parameter gesture, and releasing commits the drag.
    let start = knob.center();
    let mid = gpui::point(start.x, start.y - px(30.0));
    let end = gpui::point(start.x, start.y - px(60.0));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(mid, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(editor.read_with(&visual, |view, _| {
        view.device_panel.gesture.snapshot().is_some()
    }));

    visual.simulate_keystrokes("s");
    wait_for_soloed(&editor, &mut visual, track, true);
    assert!(
        editor.read_with(&visual, |view, _| {
            view.device_panel.gesture.snapshot().is_some()
        }),
        "soloing with `s` mid-drag must keep the active parameter gesture alive"
    );

    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("s");
    wait_for_soloed(&editor, &mut visual, track, false);

    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    flush(&editor, &mut visual);
    assert!(
        balance_value(&visual) > 0.0,
        "dragged balance parameter must still commit after mid-drag `s` solo toggles"
    );

    // 3. Inline numeric text entry: `s` yields to typing so unit suffixes like `ms`/`s` work.
    let field = visual
        .debug_bounds(Box::leak(
            format!("device-{}-parameter-2-value", device.value()).into_boxed_str(),
        ))
        .expect("balance value field");
    visual.simulate_click(field.center(), Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_keystrokes("s");
    flush(&editor, &mut visual);
    editor.read_with(&visual, |view, cx| {
        assert!(view.device_panel.has_pending_text_edit(cx));
        assert!(
            !view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .soloed(),
            "typing `s` inside numeric text entry must not toggle solo"
        );
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
}

#[gpui::test]
fn solo_reaches_the_selection_after_a_nonmodal_panel_loses_focus(cx: &mut TestAppContext) {
    let (handle, editor, track, _) = open_hosted_device_window(cx, hex_devices::eq::EQ_TYPE_ID);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(720.)));
    visual.run_until_parked();
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| view.open_undo_history(window, cx));
    });
    visual.run_until_parked();
    visual.update(|window, _| window.blur());
    visual.run_until_parked();
    for expected in [true, false] {
        visual.simulate_keystrokes("s");
        flush(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert!(view.undo_history.is_some());
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .soloed(),
                expected
            );
        });
    }
}

/// Presses S twice and checks that each press switches the solo.
fn check_solo_presses(
    editor: &gpui::Entity<EditorView>,
    visual: &mut VisualTestContext,
    track: TrackId,
    place: &str,
) {
    for expected in [true, false] {
        visual.simulate_keystrokes("s");
        flush(editor, visual);
        let soloed = editor.read_with(visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            project.track(track).unwrap().soloed()
        });
        assert_eq!(soloed, expected, "s from {place}");
    }
}

#[gpui::test]
fn solo_yields_only_to_focused_tuning_with_either_keyboard_setting(cx: &mut TestAppContext) {
    let (handle, editor, track, _) = open_hosted_device_window(cx, hex_devices::eq::EQ_TYPE_ID);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(720.)));
    visual.run_until_parked();
    // Step entry gives the note keys a destination without an instrument.
    let place_focus = |place: &str, visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.mode = match place {
                    "session" => super::super::super::EditorMode::Session,
                    _ => super::super::super::EditorMode::Arrangement,
                };
                view.midi_editor.step.enabled = place == "piano roll";
                if view.settings.tuning.open {
                    view.close_tuning(window, cx);
                }
                match place {
                    "piano roll" => view.midi_editor.focus.focus(window),
                    "tuning" => view.open_tuning(window, cx),
                    "browser" => {
                        view.browser.open = true;
                        view.browser.section = BrowserSection::Instruments;
                        view.browser_next(window, cx);
                    }
                    "nothing" => window.blur(),
                    _ => view.focus.focus(window),
                }
                cx.notify();
            });
        });
        visual.run_until_parked();
    };
    for keyboard in [false, true] {
        for place in [
            "arrangement",
            "session",
            "piano roll",
            "tuning",
            "browser",
            "nothing",
        ] {
            place_focus(place, &mut visual);
            editor.update(&mut visual, |view, _| {
                view.recording.computer_keyboard.enabled = keyboard;
            });
            if place == "tuning" {
                visual.simulate_event(gpui::KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("s").unwrap(),
                    is_held: false,
                });
                editor.read_with(&visual, |view, _| {
                    assert!(view.settings.tuning.audition_input.is_some());
                });
                visual.simulate_event(gpui::KeyUpEvent {
                    keystroke: gpui::Keystroke::parse("s").unwrap(),
                });
                flush(&editor, &mut visual);
                editor.read_with(&visual, |view, _| {
                    assert!(
                        !view
                            .state
                            .as_ref()
                            .unwrap()
                            .project
                            .track(track)
                            .unwrap()
                            .soloed()
                    );
                });
                continue;
            }
            check_solo_presses(
                &editor,
                &mut visual,
                track,
                &format!("{place}, computer keyboard {keyboard}"),
            );
        }
    }
}

#[gpui::test]
fn solo_works_after_clicking_buttons_and_the_mixer(cx: &mut TestAppContext) {
    let (handle, editor, track, _) = open_hosted_device_window(cx, hex_devices::eq::EQ_TYPE_ID);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1600.), px(900.)));
    visual.run_until_parked();
    let click = |id: String, visual: &mut VisualTestContext| {
        let at = visual
            .debug_bounds(Box::leak(id.clone().into_boxed_str()))
            .unwrap_or_else(|| panic!("missing {id}"))
            .center();
        visual.simulate_click(at, Modifiers::default());
        visual.run_until_parked();
    };
    click("transport-loop-toggle".into(), &mut visual);
    flush(&editor, &mut visual);
    check_solo_presses(&editor, &mut visual, track, "loop button");
    editor.update(&mut visual, |view, cx| {
        view.mode = super::super::super::EditorMode::Session;
        cx.notify();
    });
    visual.run_until_parked();
    click(format!("console-track-mute-{}", track.value()), &mut visual);
    flush(&editor, &mut visual);
    check_solo_presses(&editor, &mut visual, track, "mixer");
}

#[gpui::test]
fn solo_reaches_the_editor_from_its_detached_terrain_window(cx: &mut TestAppContext) {
    let (handle, editor, track, _) = open_hosted_device_window(cx, hex_devices::eq::EQ_TYPE_ID);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1600.), px(800.)));
    visual.run_until_parked();
    for id in ["show-terrain", "terrain-pop-out"] {
        let at = visual
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"))
            .center();
        visual.simulate_click(at, Modifiers::default());
        visual.run_until_parked();
    }
    let other = cx.windows().into_iter().find(|h| *h != handle).unwrap();
    let mut detached = VisualTestContext::from_window(other, cx);
    detached.run_until_parked();
    for expected in [true, false] {
        detached.simulate_keystrokes("s");
        flush(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .soloed(),
                expected
            );
        });
    }
}

#[gpui::test]
fn s_solos_from_sibling_eq_graph_browser_and_unmounted_focus_and_yields_to_search_and_modals(
    cx: &mut TestAppContext,
) {
    let (handle, editor, track, device) =
        open_hosted_device_window(cx, hex_devices::eq::EQ_TYPE_ID);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1600.0), px(720.0)));
    visual.run_until_parked();

    // 1. Sibling-mounted EQ ResponseGraph inside DeviceOverlaysView: `s` toggles solo.
    let graph = visual
        .debug_bounds(Box::leak(
            format!("eq-response-{}", device.value()).into_boxed_str(),
        ))
        .expect("eq response graph bounds");
    visual.simulate_click(graph.center(), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("s");
    wait_for_soloed(&editor, &mut visual, track, true);
    visual.simulate_keystrokes("shift-s");
    wait_for_soloed(&editor, &mut visual, track, false);
    visual.simulate_keystrokes("shift-s");
    wait_for_soloed(&editor, &mut visual, track, true);
    visual.simulate_keystrokes("alt-s");
    wait_for_soloed(&editor, &mut visual, track, false);

    // 2. Browser results focus (`hex_browser`): `s` toggles solo.
    editor.update(&mut visual, |view, cx| {
        view.browser.open = true;
        view.browser.section = BrowserSection::Instruments;
        cx.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| view.browser_next(window, cx));
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert_eq!(
            editor.read(cx).browser_key_context(window, cx),
            "hex_browser"
        );
    });
    visual.simulate_keystrokes("s");
    wait_for_soloed(&editor, &mut visual, track, true);

    // 3. Browser search (`hex_browser_search` / `hex_text_input`): `s` types into search
    //    and does not toggle solo.
    let search = visual.debug_bounds("browser-search").unwrap().center();
    visual.simulate_click(search, Modifiers::default());
    visual.simulate_keystrokes("s");
    flush(&editor, &mut visual);
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser.search.read(cx).text(), "s");
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .soloed(),
            "typing `s` in browser search must not unsolo the track"
        );
    });

    // 4. Unmounted / cleared focus: `intercept_keystrokes` recovers and toggles solo.
    visual.update(|window, _| window.blur());
    visual.run_until_parked();
    visual.simulate_keystrokes("s");
    wait_for_soloed(&editor, &mut visual, track, false);

    // 5. Strict blocking modal (`missing_media`): `s` must not toggle solo.
    let solo_event = gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("s").unwrap(),
        is_held: false,
    };
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            let focus = cx.focus_handle();
            view.settings.missing_media =
                Some(super::super::super::missing_media::Panel::test_panel(
                    view.project_generation,
                    focus,
                ));
            assert!(
                !view.handle_solo_key_down(&solo_event, window, cx),
                "`s` must not toggle solo behind missing-media modal"
            );
            view.settings.missing_media = None;
        });
    });
}

#[gpui::test]
fn s_isolates_shift_s_toggles_additively_and_alt_s_clears_all_solos(cx: &mut TestAppContext) {
    let (handle, editor, track1, _device) =
        open_hosted_device_window(cx, hex_devices::utility::UTILITY_TYPE_ID);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1600.0), px(720.0)));
    visual.run_until_parked();

    // Add two more tracks so we have 3 tracks total.
    for name in ["track 2", "track 3"] {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack { name: name.into() }
            ))));
        });
        flush(&editor, &mut visual);
    }
    let [t1, t2, t3] = editor.read_with(&visual, |view, _| {
        let tracks = view.state.as_ref().unwrap().project.tracks();
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[0].id(), track1);
        [tracks[0].id(), tracks[1].id(), tracks[2].id()]
    });
    let solo_states = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            [
                project.track(t1).unwrap().soloed(),
                project.track(t2).unwrap().soloed(),
                project.track(t3).unwrap().soloed(),
            ]
        })
    };
    let wait_for_states = |visual: &mut VisualTestContext, expected: [bool; 3]| {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            flush(&editor, visual);
            if solo_states(visual) == expected {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for solo states {expected:?}, got {:?}",
                solo_states(visual)
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    };
    let select_tracks = |visual: &mut VisualTestContext, ids: &[hex_project::TrackId]| {
        editor.update(visual, |view, cx| {
            view.selected_track = ids.first().copied();
            view.tracks.selection.replace(ids);
            cx.notify();
        });
        visual.run_until_parked();
    };

    // Select t1 and press `shift-s` -> enables t1 additively.
    select_tracks(&mut visual, &[t1]);
    visual.simulate_keystrokes("shift-s");
    wait_for_states(&mut visual, [true, false, false]);

    // Select t2 and press `shift-s` -> enables t2 WITHOUT disabling t1.
    select_tracks(&mut visual, &[t2]);
    visual.simulate_keystrokes("shift-s");
    wait_for_states(&mut visual, [true, true, false]);

    // Press `shift-s` again on t2 -> disables t2 WITHOUT disabling t1.
    visual.simulate_keystrokes("shift-s");
    wait_for_states(&mut visual, [true, false, false]);

    // Re-enable t2 with `shift-s`, then press `s` on t1 (already soloed alongside t2)
    // -> keeps t1 soloed and disables t2.
    visual.simulate_keystrokes("shift-s");
    wait_for_states(&mut visual, [true, true, false]);
    select_tracks(&mut visual, &[t1]);
    visual.simulate_keystrokes("s");
    wait_for_states(&mut visual, [true, false, false]);

    // Pressing `s` again on already-isolated t1 toggles solo off; pressing again re-isolates t1.
    visual.simulate_keystrokes("s");
    wait_for_states(&mut visual, [false, false, false]);
    visual.simulate_keystrokes("s");
    wait_for_states(&mut visual, [true, false, false]);

    // Multi-track selection [t2, t3] + `s` -> enables both and disables t1.
    select_tracks(&mut visual, &[t2, t3]);
    visual.simulate_keystrokes("s");
    wait_for_states(&mut visual, [false, true, true]);

    // Pressing `s` again on already-isolated [t2, t3] toggles solo off, then re-isolates them.
    visual.simulate_keystrokes("s");
    wait_for_states(&mut visual, [false, false, false]);
    visual.simulate_keystrokes("s");
    wait_for_states(&mut visual, [false, true, true]);

    // `alt-s` disables all solos.
    visual.simulate_keystrokes("alt-s");
    wait_for_states(&mut visual, [false, false, false]);

    // `alt-s` when nothing is soloed is a clean no-op (does not enqueue a history edit).
    let revision = editor.read_with(&visual, |view, _| view.state.as_ref().unwrap().revision);
    visual.simulate_keystrokes("alt-s");
    flush(&editor, &mut visual);
    assert_eq!(solo_states(&visual), [false, false, false]);
    assert_eq!(
        editor.read_with(&visual, |view, _| view.state.as_ref().unwrap().revision),
        revision
    );
}

#[gpui::test]
fn plugin_window_solo_keys_act_while_hex_text_keeps_focus_and_yield_to_modals(
    cx: &mut TestAppContext,
) {
    use crate::EditorShortcut::{SoloClearAll, SoloIsolate, SoloToggle, SoloToggleLock};
    let (handle, editor, track, _device) =
        open_hosted_device_window(cx, hex_devices::utility::UTILITY_TYPE_ID);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let (sender, receiver) = std::sync::mpsc::channel();
    let generation = editor.update(&mut visual, |view, _| {
        view.audio_pub.audio_events = receiver;
        view.project_generation
    });
    visual.update(|window, cx| {
        let focus = editor
            .read(cx)
            .browser
            .search
            .read(cx)
            .focus_handle()
            .clone();
        focus.focus(window);
    });
    // Poll one press and return whether it acted, with the solo and lock state.
    let press = |visual: &mut VisualTestContext, project_generation, shortcut| {
        sender
            .send(crate::EditorAudioEvent::PluginEditorShortcut {
                project_generation,
                shortcut,
            })
            .unwrap();
        let acted = editor.update(visual, |view, cx| view.poll_editor_audio_events(cx));
        flush(&editor, visual);
        editor.read_with(visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            let track = project.track(track).unwrap();
            (acted, track.soloed(), track.solo_locked())
        })
    };

    for (shortcut, soloed, locked) in [
        (SoloIsolate, true, false),
        (SoloIsolate, false, false),
        (SoloToggle, true, false),
        (SoloClearAll, false, false),
        // A locked solo is stored apart from the regular solo.
        (SoloToggleLock, false, true),
        (SoloToggleLock, false, false),
    ] {
        assert_eq!(
            press(&mut visual, generation, shortcut),
            (true, soloed, locked),
            "{shortcut:?}"
        );
    }

    // A press from a replaced project does nothing.
    assert_eq!(
        press(&mut visual, generation + 1, SoloIsolate),
        (false, false, false)
    );

    editor.update(&mut visual, |view, cx| {
        let focus = cx.focus_handle();
        view.settings.missing_media = Some(super::super::super::missing_media::Panel::test_panel(
            view.project_generation,
            focus,
        ));
    });
    assert_eq!(
        press(&mut visual, generation, SoloIsolate),
        (false, false, false)
    );
}

#[gpui::test]
fn locked_solo_uses_distinct_color_and_retains_group_lock_across_child_audits(
    cx: &mut TestAppContext,
) {
    let (handle, editor, sub, _device) =
        open_hosted_device_window(cx, hex_devices::utility::UTILITY_TYPE_ID);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1600.0), px(760.0)));
    visual.run_until_parked();

    for name in ["kick", "pad"] {
        editor.update(&mut visual, |view, _| {
            assert!(
                view.enqueue(Request::Edit(Command::from(TrackCommand::AddTrack {
                    name: name.into()
                })))
            );
        });
        flush(&editor, &mut visual);
    }
    let [_, kick, pad] = editor.read_with(&visual, |view, _| {
        let tracks = view.state.as_ref().unwrap().project.tracks();
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[0].id(), sub);
        [tracks[0].id(), tracks[1].id(), tracks[2].id()]
    });
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(Request::Edit(Command::from(TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[sub, kick]).unwrap(),
                name: "foundation".into(),
            })))
        );
    });
    flush(&editor, &mut visual);
    let foundation = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group())
            .expect("foundation group")
            .id()
    });
    visual.run_until_parked();

    let wait_for_switches = |visual: &mut VisualTestContext,
                             expected: [(TrackId, bool, bool); 4]| {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            flush(&editor, visual);
            let current = editor.read_with(visual, |view, _| {
                let project = &view.state.as_ref().unwrap().project;
                expected.map(|(id, _, _)| {
                    let t = project.track(id).unwrap();
                    (id, t.soloed(), t.solo_locked())
                })
            });
            if current == expected {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for solo switches {expected:?}, got {current:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };

    let select_track = |visual: &mut VisualTestContext, id: TrackId| {
        editor.update(visual, |view, cx| {
            view.selected_track = Some(id);
            view.tracks.selection.replace(&[id]);
            cx.notify();
        });
        visual.run_until_parked();
    };

    let solo_selector = |id: TrackId| -> &'static str {
        Box::leak(format!("track-solo-{}", id.value()).into_boxed_str())
    };
    let inactive_bg = visual.rendered_background(solo_selector(foundation));

    // Opt+click on foundation's solo button enables locked solo with the distinct violet color.
    let foundation_btn = visual.debug_bounds(solo_selector(foundation)).unwrap();
    visual.simulate_click(
        foundation_btn.center(),
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
    );
    wait_for_switches(
        &mut visual,
        [
            (foundation, false, true),
            (sub, false, false),
            (kick, false, false),
            (pad, false, false),
        ],
    );
    let locked_bg = visual.rendered_background(solo_selector(foundation));
    assert_ne!(
        locked_bg, inactive_bg,
        "locked solo must paint distinct background"
    );

    // Select sub and press `s` -> regular solo on sub (regular solo color), while foundation retains violet lock.
    select_track(&mut visual, sub);
    visual.simulate_keystrokes("s");
    wait_for_switches(
        &mut visual,
        [
            (foundation, false, true),
            (sub, true, false),
            (kick, false, false),
            (pad, false, false),
        ],
    );
    let regular_bg = visual.rendered_background(solo_selector(sub));
    assert_ne!(
        locked_bg, regular_bg,
        "locked solo color must be distinct from regular solo color"
    );
    assert_eq!(
        visual.rendered_background(solo_selector(foundation)),
        locked_bg,
        "group keeps its locked solo color while auditing a child track"
    );

    // Switch regular solo to kick via `s`, then clear regular solos via `alt-s`:
    // foundation retains its locked solo!
    select_track(&mut visual, kick);
    visual.simulate_keystrokes("s");
    wait_for_switches(
        &mut visual,
        [
            (foundation, false, true),
            (sub, false, false),
            (kick, true, false),
            (pad, false, false),
        ],
    );
    visual.simulate_keystrokes("alt-s");
    wait_for_switches(
        &mut visual,
        [
            (foundation, false, true),
            (sub, false, false),
            (kick, false, false),
            (pad, false, false),
        ],
    );

    // Verify Console view also paints locked solo distinctly and supports Opt+click / Shift+Alt+S unlock.
    editor.update(&mut visual, |view, cx| {
        view.mode = crate::editor::EditorMode::Session;
        cx.notify();
    });
    visual.run_until_parked();
    let console_foundation_sel: &'static str =
        Box::leak(format!("console-track-solo-{}", foundation.value()).into_boxed_str());
    let console_pad_sel: &'static str =
        Box::leak(format!("console-track-solo-{}", pad.value()).into_boxed_str());
    let console_locked_bg = visual.rendered_background(console_foundation_sel);
    let console_inactive_bg = visual.rendered_background(console_pad_sel);
    assert_ne!(
        console_locked_bg, console_inactive_bg,
        "console locked solo must paint distinct background"
    );
    // Regular solo pad in Console to verify locked color != console regular solo color.
    let console_pad_btn = visual.debug_bounds(console_pad_sel).unwrap();
    visual.simulate_click(console_pad_btn.center(), Modifiers::default());
    wait_for_switches(
        &mut visual,
        [
            (foundation, false, true),
            (sub, false, false),
            (kick, false, false),
            (pad, true, false),
        ],
    );
    let console_regular_bg = visual.rendered_background(console_pad_sel);
    assert_ne!(
        console_locked_bg, console_regular_bg,
        "console locked solo color must differ from console regular solo color"
    );

    // Shift+Alt+S on foundation unlocks it cleanly.
    select_track(&mut visual, foundation);
    visual.simulate_keystrokes("shift-alt-s");
    wait_for_switches(
        &mut visual,
        [
            (foundation, false, false),
            (sub, false, false),
            (kick, false, false),
            (pad, true, false),
        ],
    );
}
