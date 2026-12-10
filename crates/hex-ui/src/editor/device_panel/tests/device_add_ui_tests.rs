//! Real catalog activation at meter insertion points, across every chain owner.
use super::*;

fn pump(editor: &Entity<EditorView>, visual: &mut VisualTestContext) {
    pump_until(editor, visual, |view| !view.edit_pending());
    visual.run_until_parked();
}
fn click(visual: &mut VisualTestContext, selector: String) -> Bounds<Pixels> {
    let bounds = visual
        .debug_bounds(Box::leak(selector.into_boxed_str()))
        .unwrap();
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    bounds
}
fn utility_request(view: &EditorView, owner: DevicePanelOwner) -> Request {
    let type_id = hex_lattice_contract::DeviceTypeId::from_static("hex.utility");
    match owner {
        DevicePanelOwner::Track(track) => Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(type_id),
            before: None,
        },
        DevicePanelOwner::Main => EffectBusOwner::Main.insert_request(
            view.project_generation,
            view.state.as_ref().unwrap().revision,
            None,
            type_id,
        ),
        DevicePanelOwner::Return(id) => EffectBusOwner::Return(id).insert_request(
            view.project_generation,
            view.state.as_ref().unwrap().revision,
            None,
            type_id,
        ),
        DevicePanelOwner::Source(_) => panic!("source view does not insert effects"),
    }
}
fn focus_owner(
    editor: &Entity<EditorView>,
    visual: &mut VisualTestContext,
    owner: DevicePanelOwner,
) {
    editor.update(&mut *visual, |view, cx| {
        view.selected_track = match owner {
            DevicePanelOwner::Track(id) => Some(id),
            _ => None,
        };
        view.session_grid.focused_return = match owner {
            DevicePanelOwner::Return(id) => Some(id),
            _ => None,
        };
        view.device_panel.main_selected =
            (owner == DevicePanelOwner::Main).then_some(view.project_generation);
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(visual, |view, _| {
        assert_eq!(view.device_panel.owner, Some(owner))
    });
}
fn catalog_entry(owner: DevicePanelOwner) -> String {
    match owner {
        DevicePanelOwner::Track(_) => "add-native-effect-hex.utility".into(),
        DevicePanelOwner::Main => "add-main-effect-hex.utility".into(),
        DevicePanelOwner::Return(_) => "add-return-effect-hex.utility".into(),
        DevicePanelOwner::Source(_) => panic!("source view has no catalog"),
    }
}

#[gpui::test]
fn meter_add_inserts_at_middle_and_end_with_one_undo_in_all_owners(cx: &mut TestAppContext) {
    let (service, _, track, _, _, _) = actor_utility_fixture();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddReturnTrack {
                name: "return".into(),
            },
        )))
        .unwrap();
    let state = receive_service_event(&service).state;
    let return_id = state.project.return_tracks()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    for owner in [
        DevicePanelOwner::Track(track),
        DevicePanelOwner::Main,
        DevicePanelOwner::Return(return_id),
    ] {
        focus_owner(&editor, &mut visual, owner);
        // The track already has its instrument and Adjust; buses start empty.
        if owner != DevicePanelOwner::Track(track) {
            for _ in 0..2 {
                editor.update(&mut visual, |view, _| {
                    assert!(view.enqueue_device_barrier(utility_request(view, owner)))
                });
                pump(&editor, &mut visual);
            }
        }
        for at_end in [false, true] {
            let (original, ids, revision) = editor.read_with(&visual, |view, _| {
                let state = view.state.as_ref().unwrap();
                (
                    state.project.snapshot(),
                    chain_ids(&state.project, owner),
                    state.revision,
                )
            });
            let index = if at_end { ids.len() - 1 } else { 0 };
            let source = ids[index];
            let raw = source.value();
            let trigger_sel: &'static str =
                Box::leak(format!("device-{raw}-add-after-trigger").into_boxed_str());
            let highlight_sel: &'static str =
                Box::leak(format!("device-{raw}-add-after-highlight").into_boxed_str());
            let slide_sel: &'static str =
                Box::leak(format!("device-{raw}-add-after-slide").into_boxed_str());
            let section_sel: &'static str =
                Box::leak(format!("device-{raw}-add-after-section").into_boxed_str());
            let button_sel: &'static str =
                Box::leak(format!("device-{raw}-add-after").into_boxed_str());
            let meter_sel: &'static str =
                Box::leak(format!("device-{raw}-output-meter").into_boxed_str());

            // Move clear of the device panel so each iteration begins closed at rest.
            visual.simulate_mouse_move(point(px(900.0), px(100.0)), None, Modifiers::default());
            step_leading_slide(&editor, &mut visual, device_add::ADD_SLIDE_DURATION);

            let meter = visual.debug_bounds(meter_sel).expect("device output meter");
            let button = if at_end {
                // The trailing `+` bar stays always visible at rest without a hover trigger.
                assert!(
                    visual.debug_bounds(trigger_sel).is_none(),
                    "last + bar should stay permanently visible rather than hidden behind a trigger"
                );
                assert!(visual.debug_bounds(highlight_sel).is_none());
                assert!(visual.debug_bounds(slide_sel).is_none());
                visual
                    .debug_bounds(button_sel)
                    .expect("trailing + button must be visible at rest")
            } else {
                let trigger = visual
                    .debug_bounds(trigger_sel)
                    .expect("post-meter hover trigger");
                assert_eq!(trigger.size.width, px(device_add::ADD_TRIGGER_WIDTH));
                assert!(
                    visual.debug_bounds(button_sel).is_none(),
                    "intervening + bar ahead of another device stays hidden at rest"
                );
                assert!(visual.debug_bounds(highlight_sel).is_none());
                assert!(visual.debug_bounds(slide_sel).is_none());

                // Hovering the meter center itself must neither highlight nor open the add bar.
                visual.simulate_mouse_move(meter.center(), None, Modifiers::default());
                step_leading_slide(
                    &editor,
                    &mut visual,
                    device_add::ADD_HOVER_DELAY + device_add::ADD_SLIDE_DURATION,
                );
                assert!(visual.debug_bounds(highlight_sel).is_none());
                assert!(visual.debug_bounds(slide_sel).is_none());

                // Brief pass over the post-meter edge lights up only the highlight line.
                visual.simulate_mouse_move(trigger.center(), None, Modifiers::default());
                visual.run_until_parked();
                let highlight = visual
                    .debug_bounds(highlight_sel)
                    .expect("hovering right of meter immediately lights up the highlight line");
                assert_eq!(highlight.size.width, px(device_add::ADD_HIGHLIGHT_WIDTH));
                assert!(
                    highlight.left() >= meter.right(),
                    "highlight must sit to the right of the meter"
                );
                assert!(visual.debug_bounds(slide_sel).is_none());

                // Leaving before the hover delay clears the highlight without opening.
                visual.simulate_mouse_move(point(px(900.0), px(100.0)), None, Modifiers::default());
                visual.run_until_parked();
                assert!(visual.debug_bounds(highlight_sel).is_none());
                step_leading_slide(
                    &editor,
                    &mut visual,
                    device_add::ADD_HOVER_DELAY + device_add::ADD_SLIDE_DURATION,
                );
                assert!(visual.debug_bounds(slide_sel).is_none());

                device_add::reveal_after(&editor, &mut visual, source)
            };
            let section = visual
                .debug_bounds(section_sel)
                .expect("revealed post-meter add bar section");
            assert_eq!(section.size.width, px(device_add::ADD_BAR_WIDTH));
            assert_eq!(section.size.height, px(DEVICE_FRAME_HEIGHT));
            assert!(
                section.left() > meter.right(),
                "unified add bar must open to the right of the meter"
            );
            assert_eq!(button.size, size(px(10.0), px(10.0)));
            assert!(button.left() >= section.left() && button.right() <= section.right());

            click(&mut visual, button_sel.to_owned());
            editor.update(&mut visual, |view, _| {
                view.project_generation += 1;
                assert_eq!(device_add::before(view, owner), None);
                view.project_generation -= 1;
            });
            editor.read_with(&visual, |view, _| {
                assert!(view.device_panel.add_menu_open);
                assert_eq!(
                    device_add::before(view, owner),
                    Some(ids.get(index + 1).copied())
                );
                assert_eq!(view.state.as_ref().unwrap().project.snapshot(), original);
                assert_eq!(view.state.as_ref().unwrap().revision, revision);
            });
            visual.simulate_keystrokes("utility");
            visual.run_until_parked();
            click(&mut visual, catalog_entry(owner));
            pump(&editor, &mut visual);
            visual.update(|window, cx| {
                editor.read_with(cx, |view, _| assert!(view.focus.is_focused(window)))
            });
            editor.read_with(&visual, |view, _| {
                assert!(!view.device_panel.add_menu_open);
                let added = chain_ids(&view.state.as_ref().unwrap().project, owner);
                assert_eq!(added.len(), ids.len() + 1);
                assert_eq!(&added[..=index], &ids[..=index]);
                assert_eq!(&added[index + 2..], &ids[index + 1..]);
                assert!(!ids.contains(&added[index + 1]));
            });
            if at_end {
                // Once a new device is appended at the end, the old last `+` bar sits in
                // front of a device and hides behind a trigger while the new last `+` stays visible.
                let new_last = editor.read_with(&visual, |view, _| {
                    *chain_ids(&view.state.as_ref().unwrap().project, owner)
                        .last()
                        .unwrap()
                });
                let new_last_btn: &'static str =
                    Box::leak(format!("device-{}-add-after", new_last.value()).into_boxed_str());
                assert!(
                    visual.debug_bounds(trigger_sel).is_some()
                        && visual.debug_bounds(button_sel).is_none(),
                    "previous last + bar must hide once another device is appended after it"
                );
                assert!(
                    visual.debug_bounds(new_last_btn).is_some(),
                    "newly appended last device's + bar must stay always visible"
                );
            }
            editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
            pump(&editor, &mut visual);
            editor.read_with(&visual, |view, _| {
                let mut restored = view.state.as_ref().unwrap().project.snapshot();
                // Undo preserves monotonic allocation; it must not reuse IDs.
                assert!(restored.next_id >= original.next_id);
                restored.next_id = original.next_id;
                assert_eq!(restored, original);
            });
        }
    }
    // An open target from a different owner is cancelled, never turned into append.
    focus_owner(&editor, &mut visual, DevicePanelOwner::Track(track));
    let source = editor.read_with(&visual, |view, _| {
        chain_ids(
            &view.state.as_ref().unwrap().project,
            DevicePanelOwner::Track(track),
        )[0]
    });
    device_add::reveal_and_click_after(&editor, &mut visual, source);
    focus_owner(&editor, &mut visual, DevicePanelOwner::Main);
    let before = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    assert!(
        visual.debug_bounds("device-add-menu").is_none(),
        "changing the owner cancels the modal before any choice can run"
    );
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(!view.device_panel.add_menu_open);
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
    });
    focus_owner(&editor, &mut visual, DevicePanelOwner::Track(track));
    let source = editor.read_with(&visual, |view, _| {
        *chain_ids(
            &view.state.as_ref().unwrap().project,
            DevicePanelOwner::Track(track),
        )
        .last()
        .unwrap()
    });
    device_add::reveal_and_click_after(&editor, &mut visual, source);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::RemoveDevice(source)
        ))))
    });
    pump(&editor, &mut visual);
    let before = editor.read_with(&visual, |view, _| {
        assert_eq!(
            device_add::before(view, DevicePanelOwner::Track(track)),
            None
        );
        view.state.as_ref().unwrap().project.snapshot()
    });
    visual.simulate_keystrokes("utility");
    visual.run_until_parked();
    click(&mut visual, catalog_entry(DevicePanelOwner::Track(track)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(!view.device_panel.add_menu_open);
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[gpui::test]
fn empty_chain_section_inserts_first_device_and_hides_once_populated_in_all_owners(
    cx: &mut TestAppContext,
) {
    let (service, _, track, _, _, _) = actor_utility_fixture();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "empty".into(),
            },
        )))
        .unwrap();
    let empty_track = match receive_service_event(&service).created {
        Some(Created::Track(id)) => id,
        other => panic!("expected track, got {other:?}"),
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddReturnTrack {
                name: "return".into(),
            },
        )))
        .unwrap();
    let state = receive_service_event(&service).state;
    let return_id = state.project.return_tracks()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));

    // Non-empty track must not render the empty-chain section.
    focus_owner(&editor, &mut visual, DevicePanelOwner::Track(track));
    assert!(visual.debug_bounds("device-chain-empty-section").is_none());

    for owner in [
        DevicePanelOwner::Track(empty_track),
        DevicePanelOwner::Main,
        DevicePanelOwner::Return(return_id),
    ] {
        focus_owner(&editor, &mut visual, owner);
        let section = visual
            .debug_bounds("device-chain-empty-section")
            .expect("empty chain must show the first-device section");
        let button = visual
            .debug_bounds("device-chain-empty-add")
            .expect("empty chain section must contain the + button");
        assert_eq!(section.size.width, px(device_add::ADD_BAR_WIDTH));
        assert_eq!(section.size.height, px(DEVICE_FRAME_HEIGHT));
        assert!(button.left() >= section.left() && button.right() <= section.right());

        click(&mut visual, "device-chain-empty-add".into());
        editor.update(&mut visual, |view, _| {
            view.project_generation += 1;
            assert_eq!(device_add::before(view, owner), None);
            view.project_generation -= 1;
        });
        editor.read_with(&visual, |view, _| {
            assert!(view.device_panel.add_menu_open);
            assert_eq!(device_add::before(view, owner), Some(None));
        });

        click(&mut visual, catalog_entry(owner));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            assert_eq!(chain_ids(&state.project, owner).len(), 1);
            assert!(!view.device_panel.add_menu_open);
        });
        assert!(
            visual.debug_bounds("device-chain-empty-section").is_none(),
            "empty-chain section must disappear once the first device exists"
        );
    }
}

fn step_leading_slide(
    editor: &Entity<EditorView>,
    visual: &mut VisualTestContext,
    elapsed: std::time::Duration,
) {
    visual.executor().advance_clock(elapsed);
    editor.update(&mut *visual, |view, cx| {
        view.surfaces.device_panel.update(cx, |_, cx| cx.notify());
    });
    visual.run_until_parked();
}

fn first_drop_card_selector(owner: DevicePanelOwner, device: DeviceId) -> String {
    match owner {
        DevicePanelOwner::Track(_) => format!("device-drop-card-{}", device.value()),
        DevicePanelOwner::Main => format!("main-device-drop-card-{}", device.value()),
        DevicePanelOwner::Return(_) => format!("return-device-drop-card-{}", device.value()),
        DevicePanelOwner::Source(_) => panic!("source view has no device chain"),
    }
}

#[gpui::test]
fn populated_chain_leading_edge_hover_slides_open_and_inserts_before_first_in_all_owners(
    cx: &mut TestAppContext,
) {
    let (service, _, track, _, _, _) = actor_utility_fixture();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddReturnTrack {
                name: "return".into(),
            },
        )))
        .unwrap();
    let state = receive_service_event(&service).state;
    let return_id = state.project.return_tracks()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));

    for owner in [
        DevicePanelOwner::Track(track),
        DevicePanelOwner::Main,
        DevicePanelOwner::Return(return_id),
    ] {
        focus_owner(&editor, &mut visual, owner);
        if owner != DevicePanelOwner::Track(track) {
            editor.update(&mut visual, |view, _| {
                assert!(view.enqueue_device_barrier(utility_request(view, owner)))
            });
            pump(&editor, &mut visual);
        }

        let (original, ids) = editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            (state.project.snapshot(), chain_ids(&state.project, owner))
        });
        let first_id = ids[0];
        let first_card_selector =
            Box::leak(first_drop_card_selector(owner, first_id).into_boxed_str());

        // Move mouse clear of the device panel first so each owner starts unhovered.
        visual.simulate_mouse_move(point(px(900.0), px(100.0)), None, Modifiers::default());
        step_leading_slide(&editor, &mut visual, device_add::ADD_SLIDE_DURATION);

        let rail = visual
            .debug_bounds("device-chain-scroll")
            .expect("device chain rail");
        let trigger = visual
            .debug_bounds("device-chain-leading-add-trigger")
            .expect("populated chain keeps a leading hover trigger");
        assert_eq!(trigger.size.width, px(device_add::ADD_TRIGGER_WIDTH));
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-highlight")
                .is_none()
        );
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-slide")
                .is_none()
        );
        assert!(visual.debug_bounds("device-chain-empty-section").is_none());
        let first_card_closed = visual
            .debug_bounds(first_card_selector)
            .expect("first device card");
        assert!(
            (first_card_closed.left() - (rail.left() + px(DEVICE_CHAIN_PADDING))).abs() < px(0.5)
        );

        // Hovering the first device's header controls (outside the edge trigger) must neither highlight nor slide open.
        visual.simulate_mouse_move(
            point(rail.left() + px(15.0), rail.center().y),
            None,
            Modifiers::default(),
        );
        step_leading_slide(
            &editor,
            &mut visual,
            device_add::ADD_HOVER_DELAY + device_add::ADD_SLIDE_DURATION,
        );
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-highlight")
                .is_none()
        );
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-slide")
                .is_none()
        );
        assert!(visual.debug_bounds("device-chain-empty-section").is_none());

        // Passing briefly across the leading edge lights up only the slim highlight line without opening.
        let leading_edge = point(rail.left() + px(2.0), rail.center().y);
        visual.simulate_mouse_move(leading_edge, None, Modifiers::default());
        visual.run_until_parked();

        let highlight = visual
            .debug_bounds("device-chain-leading-add-highlight")
            .expect("hovering the leading edge immediately lights up the highlight line");
        assert_eq!(highlight.size.width, px(device_add::ADD_HIGHLIGHT_WIDTH));
        assert_eq!(
            highlight.size.height,
            px(DEVICE_FRAME_HEIGHT - device_add::ADD_HIGHLIGHT_INSET_Y * 2.0)
        );
        assert!(
            highlight.left() >= rail.left() && highlight.right() <= first_card_closed.left(),
            "highlight line must fit cleanly inside the closed leading gutter"
        );
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-slide")
                .is_none(),
            "leading add must not open immediately on hover"
        );
        let first_card_during_delay = visual
            .debug_bounds(first_card_selector)
            .expect("first card stays stationary during hover delay");
        assert!((first_card_during_delay.left() - first_card_closed.left()).abs() < px(0.5));

        // Halfway through the delay, still only the highlight line is visible.
        step_leading_slide(&editor, &mut visual, device_add::ADD_HOVER_DELAY / 2);
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-highlight")
                .is_some()
        );
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-slide")
                .is_none()
        );

        // Moving away before the delay expires clears the highlight and never opens the bar.
        visual.simulate_mouse_move(
            point(rail.left() + px(24.0), rail.center().y),
            None,
            Modifiers::default(),
        );
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-highlight")
                .is_none(),
            "leaving early must clear the highlight line immediately"
        );
        step_leading_slide(
            &editor,
            &mut visual,
            device_add::ADD_HOVER_DELAY + device_add::ADD_SLIDE_DURATION,
        );
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-slide")
                .is_none(),
            "leaving before the hover delay must never slide the add bar open"
        );
        let first_card_after_pass = visual
            .debug_bounds(first_card_selector)
            .expect("first card stays unshifted after brief pass");
        assert!((first_card_after_pass.left() - first_card_closed.left()).abs() < px(0.5));

        // Resting on the leading edge past the hover delay wakes up via timer and slides smoothly open.
        visual.simulate_mouse_move(leading_edge, None, Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-highlight")
                .is_some()
        );
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-slide")
                .is_none()
        );

        // Scheduled timer wakes the device panel at ADD_HOVER_DELAY without manual notify.
        visual.executor().advance_clock(device_add::ADD_HOVER_DELAY);
        visual.run_until_parked();

        step_leading_slide(&editor, &mut visual, device_add::ADD_SLIDE_DURATION / 2);
        let mid_slide = visual
            .debug_bounds("device-chain-leading-add-slide")
            .expect("leading add slide should appear mid-animation after hover delay");
        assert!(
            mid_slide.size.width > px(0.0) && mid_slide.size.width < px(device_add::ADD_BAR_WIDTH),
            "mid-slide width should be strictly between 0 and full width, got {:?}",
            mid_slide.size.width
        );

        step_leading_slide(&editor, &mut visual, device_add::ADD_SLIDE_DURATION);
        let full_slide = visual
            .debug_bounds("device-chain-leading-add-slide")
            .expect("leading add slide should settle open");
        assert!((full_slide.size.width - px(device_add::ADD_BAR_WIDTH)).abs() < px(0.5));
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-highlight")
                .is_none(),
            "highlight line fades away once the add bar is open"
        );
        let section = visual
            .debug_bounds("device-chain-empty-section")
            .expect("leading add section must be visible once slid open");
        let button = visual
            .debug_bounds("device-chain-empty-add")
            .expect("leading add section must expose the + button");
        assert_eq!(section.size.width, px(device_add::ADD_BAR_WIDTH));
        assert_eq!(section.size.height, px(DEVICE_FRAME_HEIGHT));
        assert!(button.left() >= section.left() && button.right() <= section.right());

        let first_card_open = visual
            .debug_bounds(first_card_selector)
            .expect("first card shifts right while leading add is open");
        let expected_shift = px(device_add::ADD_BAR_WIDTH + DEVICE_CHAIN_PADDING);
        assert!(
            ((first_card_open.left() - first_card_closed.left()) - expected_shift).abs() < px(0.5),
            "first card must shift right by {expected_shift:?}, shifted by {:?}",
            first_card_open.left() - first_card_closed.left()
        );

        // Moving onto the revealed `+` button keeps it open.
        visual.simulate_mouse_move(button.center(), None, Modifiers::default());
        step_leading_slide(&editor, &mut visual, device_add::ADD_SLIDE_DURATION);
        let kept_open = visual
            .debug_bounds("device-chain-leading-add-slide")
            .expect("moving onto revealed + button keeps it open");
        assert!((kept_open.size.width - px(device_add::ADD_BAR_WIDTH)).abs() < px(0.5));

        // Moving away onto the first device card smoothly closes it back to 0 without flashing the highlight.
        visual.simulate_mouse_move(
            point(first_card_open.center().x, rail.center().y),
            None,
            Modifiers::default(),
        );
        visual.run_until_parked();
        step_leading_slide(&editor, &mut visual, device_add::ADD_SLIDE_DURATION / 2);
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-highlight")
                .is_none(),
            "closing must not flash the hover highlight line"
        );
        let closing = visual
            .debug_bounds("device-chain-leading-add-slide")
            .expect("leading add slide should shrink smoothly while closing");
        assert!(
            closing.size.width > px(0.0) && closing.size.width < px(device_add::ADD_BAR_WIDTH),
            "closing width should be intermediate, got {:?}",
            closing.size.width
        );
        step_leading_slide(&editor, &mut visual, device_add::ADD_SLIDE_DURATION);
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-highlight")
                .is_none()
        );
        assert!(
            visual
                .debug_bounds("device-chain-leading-add-slide")
                .is_none()
        );
        assert!(visual.debug_bounds("device-chain-empty-section").is_none());
        let first_card_returned = visual
            .debug_bounds(first_card_selector)
            .expect("first card returns after collapse");
        assert!((first_card_returned.left() - first_card_closed.left()).abs() < px(0.5));

        // Re-hover the leading edge, wait out delay + slide, click `+`, and insert BEFORE the first device.
        visual.simulate_mouse_move(leading_edge, None, Modifiers::default());
        step_leading_slide(
            &editor,
            &mut visual,
            device_add::ADD_HOVER_DELAY + device_add::ADD_SLIDE_DURATION,
        );
        click(&mut visual, "device-chain-empty-add".into());
        editor.read_with(&visual, |view, _| {
            assert!(view.device_panel.add_menu_open);
            assert_eq!(device_add::before(view, owner), Some(Some(first_id)));
        });
        assert!(
            visual.debug_bounds("device-chain-empty-section").is_none(),
            "opening the picker resets the hover-revealed leading add section"
        );

        click(&mut visual, catalog_entry(owner));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert!(
                view.error.is_none(),
                "insert before first failed: {:?}",
                view.error
            );
            let added = chain_ids(&view.state.as_ref().unwrap().project, owner);
            assert_eq!(added.len(), ids.len() + 1);
            assert_eq!(&added[1..], &ids[..]);
            assert!(!ids.contains(&added[0]));
        });
        assert!(
            visual.debug_bounds("device-chain-empty-section").is_none(),
            "leading add section stays hidden after inserting before first"
        );

        editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let mut restored = view.state.as_ref().unwrap().project.snapshot();
            assert!(restored.next_id >= original.next_id);
            restored.next_id = original.next_id;
            assert_eq!(restored, original);
        });
    }
}

#[gpui::test]
fn leading_hover_add_skips_midi_processor_anchor_and_resets_on_owner_switch(
    cx: &mut TestAppContext,
) {
    let (service, _, _, _, _, _) = actor_utility_fixture();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "midi-first".into(),
            },
        )))
        .unwrap();
    let track = match receive_service_event(&service).created {
        Some(Created::Track(id)) => id,
        other => panic!("expected track, got {other:?}"),
    };
    let midi_type = hex_engine::native_device_catalog_for_class(NativeDeviceClass::MidiProcessor)
        .unwrap()
        .remove(0)
        .type_id;
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertMidiProcessor {
                track,
                state: hex_engine::default_native_device_state_for_class(
                    NativeDeviceClass::MidiProcessor,
                    midi_type,
                )
                .unwrap(),
            },
        )))
        .unwrap();
    let midi_id = match receive_service_event(&service).created {
        Some(Created::Device(id)) => id,
        other => panic!("expected midi processor, got {other:?}"),
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: hex_engine::default_native_device_state(
                    hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                )
                .unwrap(),
            },
        )))
        .unwrap();
    let event = receive_service_event(&service);
    let effect_id = match event.created {
        Some(Created::Device(id)) => id,
        other => panic!("expected effect, got {other:?}"),
    };
    let (handle, editor) = actor_editor_window(cx, service, event.state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    focus_owner(&editor, &mut visual, DevicePanelOwner::Track(track));

    // Populate Main too so we can check owner-switch reset on a populated bus.
    focus_owner(&editor, &mut visual, DevicePanelOwner::Main);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue_device_barrier(utility_request(view, DevicePanelOwner::Main)))
    });
    pump(&editor, &mut visual);
    focus_owner(&editor, &mut visual, DevicePanelOwner::Track(track));

    let rail = visual
        .debug_bounds("device-chain-scroll")
        .expect("device chain rail");
    let leading_edge = point(rail.left() + px(2.0), rail.center().y);
    visual.simulate_mouse_move(leading_edge, None, Modifiers::default());
    step_leading_slide(
        &editor,
        &mut visual,
        device_add::ADD_HOVER_DELAY + device_add::ADD_SLIDE_DURATION,
    );
    assert!(visual.debug_bounds("device-chain-empty-add").is_some());

    // Switching owner clears the hover-slide state rather than leaking it onto Main.
    visual.simulate_mouse_move(point(px(900.0), px(100.0)), None, Modifiers::default());
    focus_owner(&editor, &mut visual, DevicePanelOwner::Main);
    assert!(
        visual
            .debug_bounds("device-chain-leading-add-highlight")
            .is_none()
    );
    assert!(
        visual
            .debug_bounds("device-chain-leading-add-slide")
            .is_none()
    );

    // Return to the MIDI-processor-first track and insert a new effect from the leading `+`.
    focus_owner(&editor, &mut visual, DevicePanelOwner::Track(track));
    visual.simulate_mouse_move(leading_edge, None, Modifiers::default());
    step_leading_slide(
        &editor,
        &mut visual,
        device_add::ADD_HOVER_DELAY + device_add::ADD_SLIDE_DURATION,
    );
    click(&mut visual, "device-chain-empty-add".into());
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            device_add::before(view, DevicePanelOwner::Track(track)),
            Some(Some(effect_id)),
            "leading Target::First must skip the MIDI processor slot and anchor before the first effect"
        );
    });
    visual.simulate_keystrokes("utility");
    visual.run_until_parked();
    click(&mut visual, catalog_entry(DevicePanelOwner::Track(track)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(
            view.error.is_none(),
            "inserting effect with leading MIDI processor must succeed: {:?}",
            view.error
        );
        let ids = chain_ids(
            &view.state.as_ref().unwrap().project,
            DevicePanelOwner::Track(track),
        );
        assert_eq!(ids.len(), 3);
        assert_eq!(ids[0], midi_id);
        assert_eq!(ids[2], effect_id);
        assert_ne!(ids[1], midi_id);
        assert_ne!(ids[1], effect_id);
    });
}
