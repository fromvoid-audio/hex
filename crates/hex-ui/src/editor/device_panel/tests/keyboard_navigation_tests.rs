use super::*;

fn chain(editor: &Entity<EditorView>, cx: &mut TestAppContext, track: TrackId) -> Vec<DeviceId> {
    editor.read_with(cx, |view, _| {
        chain_ids(
            &view.state.as_ref().unwrap().project,
            DevicePanelOwner::Track(track),
        )
    })
}

fn center(visual: &mut VisualTestContext, selector: String) -> gpui::Point<gpui::Pixels> {
    visual
        .debug_bounds(Box::leak(selector.into_boxed_str()))
        .unwrap_or_else(|| panic!("missing debug bounds"))
        .center()
}

fn click_device(visual: &mut VisualTestContext, device: DeviceId, modifiers: Modifiers) {
    let point = center(visual, format!("device-drag-title-{}", device.value()));
    visual.simulate_click(point, modifiers);
    visual.run_until_parked();
}

fn apply(service: &Service, request: Request) -> Event {
    service.submit(request).unwrap();
    let event = receive_service_event(service);
    assert!(event.error.is_none(), "{:?}", event.error);
    event
}

fn settled(view: &EditorView) -> bool {
    view.worker_requests_pending == 0
        && view.pending_requests.is_empty()
        && view.device_panel.pending_duplicate.is_none()
}

#[gpui::test]
fn device_clipboard_follows_committed_settings_while_export_runs(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, _, source, device, parameter, original) = actor_utility_fixture();
    apply(
        &service,
        Request::SetDeviceParameter {
            device,
            parameter,
            value: ParameterValue::Bool(!original),
        },
    );
    let state = apply(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: "destination".into(),
        })),
    )
    .state;
    let destination = state
        .project
        .tracks()
        .iter()
        .find(|t| t.id() != source)
        .unwrap()
        .id();
    let (handle, editor) = actor_editor_window(cx, service, state, source);
    let mut visual = VisualTestContext::from_window(handle, cx);
    // The export lane has accepted its snapshot. The editor uses a separate
    // pending flag until the asynchronous completion arrives.
    editor.update(cx, |view, _| view.persistence.export_pending = true);
    visual.run_until_parked();
    click_device(&mut visual, device, Modifiers::default());
    visual.simulate_keystrokes("cmd-c");
    pump_until(&editor, cx, settled);
    editor.update(cx, |view, cx| {
        assert!(view.error.is_none(), "{:?}", view.error);
        view.selected_track = Some(destination);
        cx.notify();
    });
    visual.run_until_parked();
    let end = center(
        &mut visual,
        format!("device-drop-end-{}", destination.value()),
    );
    visual.simulate_click(end, Modifiers::default());
    visual.simulate_keystrokes("cmd-v");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    let pasted = chain(&editor, cx, destination);
    assert_eq!(pasted.len(), 1);
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_ne!(pasted[0], device);
        assert_eq!(
            project.device(pasted[0]).unwrap().state(),
            project.device(device).unwrap().state()
        );
        assert!(view.persistence.export_pending);
    });
    click_device(&mut visual, pasted[0], Modifiers::default());
    visual.simulate_keystrokes("d");
    pump_until(&editor, cx, settled);
    assert_eq!(chain(&editor, cx, destination).len(), 2);
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-z");
    pump_until(&editor, cx, settled);
    assert_eq!(chain(&editor, cx, destination), pasted);
}

#[gpui::test]
fn device_d_duplicates_single_and_group_in_place_selects_copies_and_undoes(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, first, parameter, original) = actor_utility_fixture();
    apply(
        &service,
        Request::SetDeviceParameter {
            device: first,
            parameter,
            value: ParameterValue::Bool(!original),
        },
    );
    apply(
        &service,
        Request::Edit(Command::from(
            hex_project::DeviceCommand::ToggleDeviceBypass { device: first },
        )),
    );
    let state = apply(
        &service,
        Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(state.project.device(first).unwrap().state().type_id()),
            before: None,
        },
    )
    .state;
    let second = state.project.track(track).unwrap().devices()[1].id();
    let instrument = state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let original_devices = vec![instrument, first, second];
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();

    click_device(&mut visual, first, Modifiers::default());
    visual.simulate_keystrokes("d");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    let single = chain(&editor, cx, track);
    let copy = single[2];
    assert_eq!(single, [instrument, first, copy, second]);
    assert!(!original_devices.contains(&copy));
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(view.device_panel.selected_device, Some(copy));
        assert_eq!(
            project.device(copy).unwrap().state(),
            project.device(first).unwrap().state()
        );
        assert!(project.device(copy).unwrap().bypassed());
    });

    // The same keyboard scope remains active after worker acknowledgement.
    visual.simulate_keystrokes("d");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    let repeated = chain(&editor, cx, track);
    assert_eq!(repeated, [instrument, first, copy, repeated[3], second]);
    assert!(!single.contains(&repeated[3]));
    visual.simulate_keystrokes("cmd-z");
    pump_until(&editor, cx, settled);
    assert_eq!(chain(&editor, cx, track), single);
    visual.simulate_keystrokes("cmd-z");
    pump_until(&editor, cx, settled);
    assert_eq!(chain(&editor, cx, track), original_devices);
    visual.run_until_parked();

    click_device(&mut visual, first, Modifiers::default());
    click_device(
        &mut visual,
        second,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    visual.simulate_keystrokes("d");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    let group = chain(&editor, cx, track);
    assert_eq!(group.len(), 5);
    assert_eq!(&group[..3], &original_devices);
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        for (source, copy) in [first, second].into_iter().zip(group[3..].iter().copied()) {
            assert!(!original_devices.contains(&copy));
            assert!(view.device_panel.is_selected(copy));
            assert!(!view.device_panel.is_selected(source));
            assert_eq!(
                project.device(copy).unwrap().state(),
                project.device(source).unwrap().state()
            );
        }
    });
    visual.simulate_keystrokes("cmd-z");
    pump_until(&editor, cx, settled);
    assert_eq!(chain(&editor, cx, track), original_devices);
    visual.simulate_keystrokes("cmd-shift-z");
    pump_until(&editor, cx, settled);
    assert_eq!(chain(&editor, cx, track), group);
}

#[gpui::test]
fn device_d_refuses_stale_cards_and_instruments_and_leaves_nested_text_alone(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, effect, _, _) = actor_utility_fixture();
    let instrument = state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let gain = hex_engine::native_device_view(state.project.device(effect).unwrap().state())
        .unwrap()
        .parameters
        .into_iter()
        .find(|parameter| parameter.descriptor.label == "gain")
        .unwrap()
        .descriptor
        .id;
    let newer = apply(
        &service,
        Request::Edit(Command::from(hex_project::TrackCommand::RenameTrack {
            track,
            name: "newer revision".into(),
        })),
    )
    .state;
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();
    click_device(&mut visual, effect, Modifiers::default());
    // Advance the view revision without repainting the focused card.
    visual.update(|window, cx| {
        editor.update(cx, |view, _| view.state = Some(newer.clone()));
        window.dispatch_keystroke(gpui::Keystroke::parse("d").unwrap(), cx);
        editor.update(cx, |view, cx| {
            assert!(settled(view));
            assert_eq!(
                view.error.as_deref(),
                Some("device copy canceled · selection changed")
            );
            cx.notify();
        });
    });
    visual.run_until_parked();

    click_device(&mut visual, instrument, Modifiers::default());
    visual.simulate_keystrokes("d");
    editor.read_with(cx, |view, _| {
        assert!(settled(view));
        assert_eq!(
            view.error.as_deref(),
            Some("destination cannot accept another instrument")
        );
    });
    click_device(&mut visual, effect, Modifiers::default());
    enter_typed_value(&mut visual, effect, gain, "1");
    visual.simulate_keystrokes("d");
    editor.read_with(cx, |view, cx| {
        let ParameterControl::Float { entity, .. } = &view.device_panel.controls[&ParameterKey {
            device: effect,
            parameter: gain,
        }] else {
            panic!("gain control")
        };
        assert_eq!(entity.read(cx).display_text(), "1d");
        assert!(settled(view));
        assert_eq!(view.state.as_ref().unwrap().revision, newer.revision);
    });
}

#[gpui::test]
fn device_d_copies_a_nested_unit_after_its_children_and_preserves_newer_selection(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, root, _, _) = actor_utility_fixture();
    let authored = state.project.device(root).unwrap().state().clone();
    let child_event = apply(
        &service,
        Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertNestedDevice {
                parent: root,
                state: authored.clone(),
            },
        )),
    );
    let Some(Created::Device(child)) = child_event.created else {
        panic!("child")
    };
    let next_event = apply(
        &service,
        Request::Edit(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: authored,
        })),
    );
    let Some(Created::Device(next)) = next_event.created else {
        panic!("next")
    };
    let (handle, editor) = actor_editor_window(cx, service, next_event.state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();
    click_device(&mut visual, root, Modifiers::default());
    visual.simulate_keystrokes("d");
    // Move selection while the worker's terminal still belongs to the copy.
    assert!(editor.read_with(cx, |view, _| view.device_panel.pending_duplicate.is_some()));
    click_device(&mut visual, next, Modifiers::default());
    pump_until(&editor, cx, settled);
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let devices = project.track(track).unwrap().devices();
        assert_eq!(devices.len(), 5);
        assert_eq!(
            [devices[0].id(), devices[1].id(), devices[4].id()],
            [root, child, next]
        );
        assert_eq!(devices[1].parent(), Some(root));
        assert_eq!(devices[2].parent(), None);
        assert_eq!(devices[3].parent(), Some(devices[2].id()));
        assert_eq!(view.device_panel.selected_device, Some(next));
    });
}

#[gpui::test]
fn arrows_step_devices_and_paste_lands_in_the_clicked_gap(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, first, _, _) = actor_utility_fixture();
    let type_id = state.project.device(first).unwrap().state().type_id();
    service
        .submit(Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(type_id),
            before: None,
        })
        .unwrap();
    let state = receive_service_event(&service).state;
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();
    // Instrument, first effect, second effect.
    let order = chain(&editor, cx, track);
    assert_eq!(order.len(), 3);
    let selected = |editor: &Entity<EditorView>, cx: &mut TestAppContext| {
        editor.read_with(cx, |view, _| view.device_panel.selected_device)
    };

    let title = center(
        &mut visual,
        format!("device-drag-title-{}", order[1].value()),
    );
    visual.simulate_click(title, Modifiers::default());
    visual.simulate_keystrokes("right");
    assert_eq!(selected(&editor, cx), Some(order[2]));
    visual.simulate_keystrokes("right");
    assert_eq!(selected(&editor, cx), Some(order[2]), "end does not wrap");
    visual.simulate_keystrokes("left left");
    assert_eq!(selected(&editor, cx), Some(order[0]));
    let focused = visual.update(|window, cx| {
        editor.update(cx, |view, _| {
            view.device_panel
                .chain_window
                .device_is_focused(order[0], window)
        })
    });
    assert!(focused, "the stepped-to card owns delete/copy keys");

    visual.simulate_keystrokes("right");
    visual.simulate_keystrokes("cmd-c");
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0 && view.pending_requests.is_empty()
    });

    // Paste between the two effects.
    let gap = center(&mut visual, format!("device-insert-{}", order[2].value()));
    visual.simulate_click(gap, Modifiers::default());
    editor.read_with(cx, |view, _| {
        assert!(view.device_panel.selected_device.is_none());
        assert!(view.device_panel.insertion_is(Some(order[2])));
    });
    visual.simulate_keystrokes("cmd-v");
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && chain_ids(
                &view.state.as_ref().unwrap().project,
                DevicePanelOwner::Track(track),
            )
            .len()
                == 4
    });
    let pasted = chain(&editor, cx, track);
    assert_eq!(&pasted[..2], &order[..2]);
    assert_eq!(pasted[3], order[2], "pasted before the clicked gap");
    visual.run_until_parked();
    visual.simulate_keystrokes("left");
    assert_eq!(
        selected(&editor, cx),
        Some(pasted[2]),
        "left from a gap selects the device before it"
    );

    // The chain tail is the gap after the last device.
    let tail = center(&mut visual, format!("device-drop-end-{}", track.value()));
    visual.simulate_click(tail, Modifiers::default());
    editor.read_with(cx, |view, _| assert!(view.device_panel.insertion_is(None)));
    visual.simulate_keystrokes("cmd-v");
    pump_until(&editor, cx, |view| {
        chain_ids(
            &view.state.as_ref().unwrap().project,
            DevicePanelOwner::Track(track),
        )
        .len()
            == 5
    });
    let appended = chain(&editor, cx, track);
    assert_eq!(&appended[..4], &pasted[..]);
}

#[gpui::test]
fn device_d_transfers_focus_to_new_copy_for_delete_bypass_fold_compare_and_preset_shortcuts(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, effect, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();

    // Duplicate the effect card with `d`.
    click_device(&mut visual, effect, Modifiers::default());
    visual.simulate_keystrokes("d");
    pump_until(&editor, cx, |view| {
        settled(view)
            && view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()
                .len()
                == 2
    });
    visual.run_until_parked();

    let copy = editor.read_with(cx, |view, _| {
        let devices = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices();
        assert_eq!(devices[0].id(), effect);
        let copy = devices[1].id();
        assert_eq!(view.device_panel.selected_device, Some(copy));
        copy
    });
    let (copy_focused, rail_focused) = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            (
                view.device_panel
                    .chain_window
                    .device_is_focused(copy, window),
                view.device_panel
                    .chain_window
                    .selection_focus(cx)
                    .is_focused(window),
            )
        })
    });
    assert!(
        copy_focused,
        "duplicating with `d` must move keyboard focus onto the newly created copy card"
    );
    assert!(!rail_focused, "focus must not remain trapped on the rail");

    // Bypass (`/` and `c`) act on the new copy immediately.
    visual.simulate_keystrokes("/");
    pump_until(&editor, cx, |view| {
        settled(view)
            && view
                .state
                .as_ref()
                .unwrap()
                .project
                .device(copy)
                .unwrap()
                .bypassed()
    });
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(project.device(copy).unwrap().bypassed());
        assert!(!project.device(effect).unwrap().bypassed());
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("c");
    pump_until(&editor, cx, |view| {
        settled(view)
            && !view
                .state
                .as_ref()
                .unwrap()
                .project
                .device(copy)
                .unwrap()
                .bypassed()
    });
    visual.run_until_parked();

    // Fold (`-`) and unfold (`+`) act on the new copy immediately.
    visual.simulate_keystrokes("-");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(view.device_panel.collapsed.contains(&copy));
        assert!(!view.device_panel.collapsed.contains(&effect));
    });
    visual.simulate_keystrokes("+");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(!view.device_panel.collapsed.contains(&copy));
    });

    // Toggle A/B (`'`) acts on the new copy immediately.
    visual.simulate_keystrokes("'");
    pump_until(&editor, cx, |view| {
        settled(view)
            && view
                .state
                .as_ref()
                .unwrap()
                .project
                .device(copy)
                .unwrap()
                .active_variant()
                == hex_project::DeviceVariant::B
    });
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(
            project.device(copy).unwrap().active_variant(),
            hex_project::DeviceVariant::B
        );
        assert_eq!(
            project.device(effect).unwrap().active_variant(),
            hex_project::DeviceVariant::A
        );
    });
    visual.run_until_parked();

    // Preset menu (`shift-f10`) opens on the new copy immediately, then `escape` restores card focus.
    visual.simulate_keystrokes("shift-f10");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(
            view.interaction.context_menu.is_some(),
            "shift-f10 must open the preset menu on the duplicated copy"
        );
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(view.interaction.context_menu.is_none())
    });

    // Delete (`backspace`) removes the new copy immediately.
    visual.simulate_keystrokes("backspace");
    pump_until(&editor, cx, |view| {
        settled(view)
            && view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()
                .len()
                == 1
    });
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let devices = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].id(), effect);
    });

    // Duplicate again and verify `x` also removes the new copy immediately.
    click_device(&mut visual, effect, Modifiers::default());
    visual.simulate_keystrokes("d");
    pump_until(&editor, cx, |view| {
        settled(view)
            && view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()
                .len()
                == 2
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("x");
    pump_until(&editor, cx, |view| {
        settled(view)
            && view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()
                .len()
                == 1
    });
    editor.read_with(cx, |view, _| {
        let devices = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].id(), effect);
    });
}

#[gpui::test]
fn device_d_preserves_explicit_focus_moved_elsewhere_during_prepare(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, effect, _, _) = actor_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();

    click_device(&mut visual, effect, Modifiers::default());
    visual.simulate_keystrokes("d");
    assert!(editor.read_with(cx, |view, _| view.device_panel.pending_duplicate.is_some()));

    // Explicitly move focus away from the rail (e.g. to browser search) before preparation finishes.
    visual.update(|window, cx| {
        editor.read_with(cx, |view, cx| {
            view.browser.search.read(cx).focus(window);
        });
    });

    pump_until(&editor, cx, |view| {
        settled(view)
            && view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()
                .len()
                == 2
    });
    visual.run_until_parked();

    let copy = editor.read_with(cx, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices()[1]
            .id()
    });
    let (search_focused, copy_focused) = visual.update(|window, cx| {
        editor.read_with(cx, |view, cx| {
            (
                view.browser
                    .search
                    .read(cx)
                    .focus_handle()
                    .is_focused(window),
                view.device_panel
                    .chain_window
                    .device_is_focused(copy, window),
            )
        })
    });
    assert!(
        search_focused,
        "explicit user focus move during duplicate must not be stolen back"
    );
    assert!(!copy_focused);
}

#[gpui::test]
fn device_slash_toggles_multiple_selected_devices_uniformly_and_back_on(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, first, _, _) = actor_utility_fixture();
    let state = apply(
        &service,
        Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(state.project.device(first).unwrap().state().type_id()),
            before: None,
        },
    )
    .state;
    let second = state.project.track(track).unwrap().devices()[1].id();
    let instrument = state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();

    // Pre-bypass `first` so the multi-selection [instrument, first, second] is mixed (on, off, on).
    click_device(&mut visual, first, Modifiers::default());
    visual.simulate_keystrokes("/");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(project.device(first).unwrap().bypassed());
        assert!(!project.device(instrument).unwrap().bypassed());
        assert!(!project.device(second).unwrap().bypassed());
    });

    // Select all three devices (instrument + first + second) via Shift-click.
    click_device(&mut visual, instrument, Modifiers::default());
    click_device(
        &mut visual,
        second,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );

    // 1. Pressing `/` on a mixed selection must bypass every enabled selected device
    //    (leaving already-bypassed `first` bypassed) and show all three bypassed immediately.
    visual.simulate_keystrokes("/");
    editor.read_with(cx, |view, _| {
        assert_eq!(view.error, None, "multi-device `/` must not set an error");
        let project = &view.state.as_ref().unwrap().project;
        for id in [instrument, first, second] {
            assert!(
                view.device_panel
                    .displayed_bypass(id, project.device(id).unwrap().bypassed()),
                "device {id:?} must display bypassed immediately before worker ACK"
            );
        }
    });
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.error, None);
        let project = &view.state.as_ref().unwrap().project;
        for id in [instrument, first, second] {
            assert!(
                project.device(id).unwrap().bypassed(),
                "device {id:?} must be canonically bypassed"
            );
        }
    });

    // 2. Pressing `/` again when all selected devices are bypassed must re-enable all of them.
    visual.simulate_keystrokes("/");
    editor.read_with(cx, |view, _| {
        assert_eq!(view.error, None);
        let project = &view.state.as_ref().unwrap().project;
        for id in [instrument, first, second] {
            assert!(
                !view
                    .device_panel
                    .displayed_bypass(id, project.device(id).unwrap().bypassed()),
                "device {id:?} must display enabled immediately before worker ACK"
            );
        }
    });
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.error, None);
        let project = &view.state.as_ref().unwrap().project;
        for id in [instrument, first, second] {
            assert!(
                !project.device(id).unwrap().bypassed(),
                "device {id:?} must be canonically re-enabled"
            );
        }
    });
}

#[gpui::test]
fn device_x_and_backspace_remove_multiple_selected_devices_and_undo_atomically(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, first, _, _) = actor_utility_fixture();
    let state = apply(
        &service,
        Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(state.project.device(first).unwrap().state().type_id()),
            before: None,
        },
    )
    .state;
    let second = state.project.track(track).unwrap().devices()[1].id();
    let instrument = state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let all_devices = vec![instrument, first, second];
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();

    // 1. Select both effects [first, second] and remove them with `x`, then undo with `cmd-z`.
    click_device(&mut visual, first, Modifiers::default());
    click_device(
        &mut visual,
        second,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    visual.simulate_keystrokes("x");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.error, None, "multi-device `x` must not set an error");
    });
    assert_eq!(chain(&editor, cx, track), [instrument]);

    visual.simulate_keystrokes("cmd-z");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    assert_eq!(chain(&editor, cx, track), all_devices);

    // 2. Select instrument + both effects and remove all three with `backspace`, then undo.
    click_device(&mut visual, instrument, Modifiers::default());
    click_device(
        &mut visual,
        second,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    visual.simulate_keystrokes("backspace");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.error, None,
            "multi-device `backspace` must not set an error"
        );
    });
    assert!(chain(&editor, cx, track).is_empty());

    visual.simulate_keystrokes("cmd-z");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    assert_eq!(chain(&editor, cx, track), all_devices);
}

#[gpui::test]
fn undoing_device_deletion_restores_selection_and_card_focus_for_follow_up_shortcuts(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, first, _, _) = actor_utility_fixture();
    let state = apply(
        &service,
        Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(state.project.device(first).unwrap().state().type_id()),
            before: None,
        },
    )
    .state;
    let second = state.project.track(track).unwrap().devices()[1].id();
    let instrument = state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let all_devices = vec![instrument, first, second];
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();

    // 1. Select [first, second] (anchor = first, primary = second), delete with `x`, then Undo.
    click_device(&mut visual, first, Modifiers::default());
    click_device(
        &mut visual,
        second,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    visual.simulate_keystrokes("x");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    assert_eq!(chain(&editor, cx, track), [instrument]);

    visual.simulate_keystrokes("cmd-z");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    assert_eq!(chain(&editor, cx, track), all_devices);
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.device_panel.selected_device,
            Some(second),
            "undo must restore primary selected device"
        );
        assert!(
            view.device_panel.is_selected(first),
            "undo must restore multi-selected secondary device"
        );
        assert!(!view.device_panel.is_selected(instrument));
        assert_eq!(view.device_panel.selection_anchor, Some(first));
    });
    let primary_focused = visual.update(|window, cx| {
        editor.update(cx, |view, _| {
            view.device_panel
                .chain_window
                .device_is_focused(second, window)
        })
    });
    assert!(
        primary_focused,
        "undo while focus remained on the device rail must restore focus to the primary card"
    );

    // 2. Immediate follow-up `/` acts on both restored selected devices without extra clicks.
    visual.simulate_keystrokes("/");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(project.device(first).unwrap().bypassed());
        assert!(project.device(second).unwrap().bypassed());
        assert!(!project.device(instrument).unwrap().bypassed());
    });

    // Undo the bypass, then verify Redo -> Undo of the deletion still restores selection.
    visual.simulate_keystrokes("cmd-z");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    visual.simulate_keystrokes("x");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    assert_eq!(chain(&editor, cx, track), [instrument]);
    visual.simulate_keystrokes("cmd-z");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    assert_eq!(chain(&editor, cx, track), all_devices);
    visual.simulate_keystrokes("cmd-shift-z");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    assert_eq!(chain(&editor, cx, track), [instrument]);
    visual.simulate_keystrokes("cmd-z");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    assert_eq!(chain(&editor, cx, track), all_devices);
    editor.read_with(cx, |view, _| {
        assert_eq!(view.device_panel.selected_device, Some(second));
        assert!(view.device_panel.is_selected(first));
    });

    // 3. Single-device deletion where focus moves back to the arrangement before Undo:
    // selection is restored, but arrangement focus is not stolen.
    click_device(&mut visual, first, Modifiers::default());
    visual.simulate_keystrokes("backspace");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    assert_eq!(chain(&editor, cx, track), [instrument, second]);
    visual.update(|window, cx| {
        editor.update(cx, |view, _| view.focus.focus(window));
    });
    visual.simulate_keystrokes("cmd-z");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    assert_eq!(chain(&editor, cx, track), all_devices);
    editor.read_with(cx, |view, _| {
        assert_eq!(view.device_panel.selected_device, Some(first));
        assert!(!view.device_panel.is_selected(second));
    });
    let editor_kept_focus =
        visual.update(|window, cx| editor.update(cx, |view, _| view.focus.is_focused(window)));
    assert!(
        editor_kept_focus,
        "undoing deletion while focused elsewhere must not steal focus from the editor"
    );
}

#[gpui::test]
fn device_cmd_a_selects_all_devices_from_card_or_rail_and_preserves_nested_numeric_input(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, first, _, _) = actor_utility_fixture();
    let state = apply(
        &service,
        Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(state.project.device(first).unwrap().state().type_id()),
            before: None,
        },
    )
    .state;
    let second = state.project.track(track).unwrap().devices()[1].id();
    let instrument = state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let all_devices = vec![instrument, first, second];
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();

    // 1. From a focused device card (`first`), `cmd-a` selects all devices in the chain
    // and keeps `first` focused as primary so immediate `-` collapses every device.
    click_device(&mut visual, first, Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.device_panel.selected_device,
            Some(first),
            "cmd-a from card focus must keep the focused card as primary"
        );
        for id in &all_devices {
            assert!(
                view.device_panel.is_selected(*id),
                "cmd-a must select every device in the chain"
            );
        }
        assert_eq!(view.device_panel.selection_anchor, Some(instrument));
    });
    visual.simulate_keystrokes("-");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        for id in &all_devices {
            assert!(
                view.device_panel.collapsed.contains(id),
                "immediate `-` after cmd-a must collapse every selected device"
            );
        }
    });
    visual.simulate_keystrokes("-");
    visual.run_until_parked();

    // 2. From the device rail (an insertion gap), `cmd-a` selects all devices and focuses the first.
    let gap = center(&mut visual, format!("device-insert-{}", second.value()));
    visual.simulate_click(gap, Modifiers::default());
    editor.read_with(cx, |view, _| {
        assert!(view.device_panel.selected_device.is_none());
    });
    visual.simulate_keystrokes("cmd-a");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.device_panel.selected_device, Some(instrument));
        for id in &all_devices {
            assert!(view.device_panel.is_selected(*id));
        }
    });
    let first_focused = visual.update(|window, cx| {
        editor.update(cx, |view, _| {
            view.device_panel
                .chain_window
                .device_is_focused(instrument, window)
        })
    });
    assert!(
        first_focused,
        "cmd-a from the rail must focus the primary device card for follow-up shortcuts"
    );

    // 3. Immediate `x` removes all selected devices; `cmd-a` on an empty chain is a clean no-op.
    visual.simulate_keystrokes("x");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    assert!(chain(&editor, cx, track).is_empty());
    visual.simulate_keystrokes("cmd-a");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(view.device_panel.selected_device.is_none());
        assert!(view.error.is_none());
    });
    visual.simulate_keystrokes("cmd-z");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    assert_eq!(chain(&editor, cx, track), all_devices);

    // 4. Inside a nested numeric parameter control, `cmd-a` selects numeric text, not devices.
    click_device(&mut visual, first, Modifiers::default());
    let field = visual
        .debug_bounds(Box::leak(
            format!("device-{}-parameter-1-value", first.value()).into_boxed_str(),
        ))
        .expect("utility numeric field");
    visual.simulate_click(field.center(), Modifiers::default());
    visual.simulate_keystrokes("cmd-a 0");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.device_panel.selected_device, Some(first));
        assert!(
            !view.device_panel.is_selected(second),
            "cmd-a inside a numeric control must not select other devices in the chain"
        );
        assert!(!view.device_panel.is_selected(instrument));
    });
}

#[gpui::test]
fn cmd_a_then_bypass_toggles_three_selected_devices_in_one_atomic_edit_and_undo(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, first, _, _) = actor_utility_fixture();
    let type_id = state.project.device(first).unwrap().state().type_id();
    let _state = apply(
        &service,
        Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(type_id),
            before: None,
        },
    )
    .state;
    let state = apply(
        &service,
        Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(type_id),
            before: None,
        },
    )
    .state;
    let all_devices = chain_ids(&state.project, DevicePanelOwner::Track(track));
    assert!(
        all_devices.len() >= 4,
        "fixture must contain at least 4 devices to exceed RUNTIME_CELLS if unbatched"
    );

    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();

    click_device(&mut visual, first, Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.run_until_parked();
    let rev_before = editor.read_with(cx, |view, _| view.state.as_ref().unwrap().revision);

    // Pressing `/` with 4 devices selected must submit ONE atomic batch edit
    // (one revision increment), bypass all 4 devices, and restore all 4 on one `cmd-z`.
    visual.simulate_keystrokes("/");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let state = view.state.as_ref().unwrap();
        assert_eq!(
            state.revision,
            rev_before + 1,
            "multi-device bypass must commit in a single revision"
        );
        for &id in &all_devices {
            assert!(
                state.project.device(id).unwrap().bypassed(),
                "device {} should be bypassed",
                id.value()
            );
        }
    });

    visual.simulate_keystrokes("cmd-z");
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        for &id in &all_devices {
            assert!(
                !project.device(id).unwrap().bypassed(),
                "single undo must un-bypass device {}",
                id.value()
            );
        }
    });
}
