use super::*;

fn node_window(
    cx: &mut TestAppContext,
    x: f32,
) -> (
    gpui::AnyWindowHandle,
    gpui::Entity<EditorView>,
    graph_layout_tests::BrowserRoot,
    DeviceId,
) {
    let (service, state, track, device) = fixture();
    let (handle, editor, root) = graph_layout_tests::bounded_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.simulate_resize(size(px(1500.0), px(650.0)));
    visual.run_until_parked();
    let start = plot(&mut visual, device, x, 0.5);
    eq_double_click(&mut visual, start);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes.len() == 1
    });
    (handle, editor, root, device)
}

#[gpui::test]
fn eq_graph_drag_remembers_the_latest_axis_for_arrangement_automation(cx: &mut TestAppContext) {
    use hex_devices::eq::NodeParameter;
    use hex_lattice_contract::DeviceAutomationTarget;

    let (handle, editor, _root, device) = node_window(cx, 0.5);
    let node = editor.read_with(cx, |view, _| read(view, device).nodes[0]);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let start = plot(&mut visual, device, 0.5, 0.5);
    let horizontal = plot(&mut visual, device, 0.65, 0.5);
    let vertical = plot(&mut visual, device, 0.65, 0.68);
    let modifiers = Modifiers::default();
    visual.simulate_mouse_down(start, MouseButton::Left, modifiers);
    for (position, parameter) in [
        (horizontal, NodeParameter::Frequency),
        (vertical, NodeParameter::Gain),
    ] {
        visual.simulate_mouse_move(position, Some(MouseButton::Left), modifiers);
        visual.update(|_, cx| {
            let view = editor.read(cx);
            assert!(!view.tracks.automation_view.enabled);
            let target = view
                .tracks
                .automation_view
                .devices
                .main_target_for_test()
                .unwrap();
            assert_eq!(target.device, device);
            assert_eq!(
                target.kind,
                DeviceAutomationTarget::Parameter(node.id.parameter(parameter).unwrap())
            );
        });
    }
    visual.simulate_mouse_up(vertical, MouseButton::Left, modifiers);
    pump_until(&editor, cx, settled);
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.tracks
                .automation_view
                .devices
                .main_target_for_test()
                .unwrap()
                .kind,
            DeviceAutomationTarget::Parameter(node.id.parameter(NodeParameter::Gain).unwrap())
        );
    });
}

#[gpui::test]
fn eq_graph_follows_authored_gain_on_the_applied_playback_source(cx: &mut TestAppContext) {
    use crate::editor::worker_ui_fixture;
    use hex_devices::eq::{Node, NodeId, NodeParameter};
    use hex_engine::PlaybackCommand;
    use hex_project::{AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime};
    use std::sync::atomic::Ordering::Acquire;

    let node = NodeId::new(1).unwrap();
    let gain = node.parameter(NodeParameter::Gain).unwrap();
    let dragged = NodeId::new(2).unwrap();
    let mut eq = EqState::default();
    eq.add(Node::new(node, 1000.0, 0.0, 0).unwrap()).unwrap();
    eq.add(Node::new(dragged, 5000.0, 0.0, 0).unwrap()).unwrap();
    let insert = Command::from(hex_project::TrackCommand::InsertTrackWithDevice {
        name: "eq source".into(),
        before_track: None,
        slot: hex_project::TrackDeviceSlot::Effect,
        state: eq.encode().unwrap(),
    });
    let mut model =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
    worker_ui_fixture::seed_blank_scenes(&mut model);
    let Created::Track(track) = model.execute(insert.clone()).unwrap() else {
        panic!("expected an audio track");
    };
    let device = model.project().track(track).unwrap().devices()[0].id();
    let mut fixture = worker_ui_fixture::open(
        cx,
        vec![
            insert,
            Command::from(hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: gain,
                points: [0.25, 0.75]
                    .into_iter()
                    .enumerate()
                    .map(|(index, value)| AutomationPoint {
                        beat: BeatTime::from_raw(index as u64 * BeatTime::ONE.raw()),
                        value: AutomationValue::new(value).unwrap(),
                        outgoing: AutomationInterpolation::Linear,
                    })
                    .collect(),
            }),
            Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 0,
                end: 96_000,
                enabled: true,
            }),
        ],
    );
    let editor = fixture.editor.clone();
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.simulate_resize(size(px(1500.0), px(650.0)));
    editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(track);
        view.device_panel.owner = Some(DevicePanelOwner::Track(track));
        view.device_panel.active = true;
        view.audio_detail.clip_view_open = true;
        cx.notify();
    });
    visual.run_until_parked();
    let graph = editor.read_with(&visual, |view, _| eq_panel::graph_for_test(view, device));
    let y = |visual: &VisualTestContext| {
        graph.read_with(visual, |graph, _| {
            graph.node_position(node.value()).unwrap()[1]
        })
    };
    assert!((y(&visual) - 0.5).abs() < 0.001);
    editor.update(&mut visual, |view, _| {
        view.queue_audio_command(PlaybackCommand::PlayFrom(0));
    });
    for (blocks, expected) in [(1, 0.25), (374, 0.75)] {
        for _ in 0..blocks {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        }
        editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            (y(&visual) - expected).abs() < 0.01,
            "after {blocks} blocks: {}",
            y(&visual)
        );
        assert_eq!(
            editor.read_with(&visual, |view, _| read(view, device).nodes[0].gain_db),
            0.0
        );
    }

    let applied = || {
        fixture
            .backend
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire)
    };
    let before_preview = applied();
    let [start_x, start_y] = graph.read_with(&visual, |graph, _| {
        graph.node_position(dragged.value()).unwrap()
    });
    let start = plot(&mut visual, device, start_x, start_y);
    let end = plot(&mut visual, device, start_x - 0.1, 0.65);
    let modifiers = Modifiers::default();
    visual.simulate_mouse_down(start, MouseButton::Left, modifiers);
    visual.simulate_mouse_move(end, Some(MouseButton::Left), modifiers);

    let deadline = crate::test_wait::hang_deadline();
    let preview = loop {
        editor.update(&mut visual, |view, cx| view.tick(cx));
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let revision = fixture
            .backend
            .status()
            .unwrap()
            .applied_revision
            .load(Acquire);
        if revision > before_preview {
            break revision;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "preview callback never applied"
        );
        std::thread::yield_now();
    };
    editor.update(&mut visual, |view, cx| {
        assert_eq!(
            view.audio_pub
                .audible_playback
                .as_ref()
                .unwrap()
                .audio_revision,
            before_preview
        );
        assert!(view.device_panel.gesture.snapshot().is_some());
        cx.notify();
    });
    // Paint while the real callback is ahead of the view's metadata.
    visual.run_until_parked();
    assert!(
        (y(&visual) - 0.75).abs() < 0.01,
        "automation fell back to the original node position while preview {preview} was awaiting its view receipt"
    );
    graph.read_with(&visual, |graph, _| {
        let [x, y] = graph.node_position(dragged.value()).unwrap();
        assert!((x - (start_x - 0.1)).abs() < 0.01);
        assert!((y - 0.65).abs() < 0.01);
    });
    pump_until(&editor, cx, |view| {
        view.audio_pub
            .audible_playback
            .as_ref()
            .unwrap()
            .audio_revision
            == preview
    });
    assert!((y(&visual) - 0.75).abs() < 0.01);

    visual.simulate_mouse_up(end, MouseButton::Left, modifiers);
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let committed = editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            cx.notify();
            settled(view)
                && view
                    .audio_pub
                    .audible_playback
                    .as_ref()
                    .is_some_and(|candidate| {
                        candidate.audio_revision > preview
                            && candidate.device_preview_identity.is_none()
                    })
        });
        if committed {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "drag commit never applied"
        );
        std::thread::yield_now();
    }
    visual.run_until_parked();
    assert!((y(&visual) - 0.75).abs() < 0.01);
    editor.update(&mut visual, |view, _| {
        view.queue_audio_command(PlaybackCommand::Pause);
    });
    let deadline = crate::test_wait::hang_deadline();
    while fixture.backend.status().unwrap().playing.load(Acquire) {
        editor.update(&mut visual, |view, cx| view.tick(cx));
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        assert!(std::time::Instant::now() < deadline, "pause never applied");
        std::thread::yield_now();
    }
    editor.update(&mut visual, |view, cx| {
        view.tick(cx);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        (y(&visual) - 0.5).abs() < 0.001,
        "paused node y: {}",
        y(&visual)
    );
    fixture.finish(cx);
}

#[gpui::test]
fn eq_command_bell_drag_changes_only_q_and_has_one_canonical_undo_redo(cx: &mut TestAppContext) {
    let (handle, editor, _root, device) = node_window(cx, 0.5);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let before = editor.read_with(cx, |view, _| read(view, device));
    let start = plot(&mut visual, device, 0.5, 0.5);
    let moved = plot(&mut visual, device, 0.72, 0.73);
    // Option-drag no longer edits Q; it moves frequency and gain like an ordinary drag.
    let option = Modifiers::alt();
    visual.simulate_mouse_down(start, MouseButton::Left, option);
    visual.simulate_mouse_move(moved, Some(MouseButton::Left), option);
    visual.simulate_mouse_up(moved, MouseButton::Left, option);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[0].frequency_hz != before.nodes[0].frequency_hz
    });
    let after_option = editor.read_with(cx, |view, _| read(view, device));
    assert_eq!(after_option.nodes[0].q, before.nodes[0].q);
    assert_ne!(after_option.nodes[0].gain_db, before.nodes[0].gain_db);
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
    visual.run_until_parked();

    let command = Modifiers::command();
    visual.simulate_mouse_down(start, MouseButton::Left, command);
    visual.simulate_mouse_move(moved, Some(MouseButton::Left), command);
    // Modifiers are captured at press, including a release before mouse-up.
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[0].q != before.nodes[0].q
    });
    let after = editor.read_with(cx, |view, _| read(view, device));
    let a = after.nodes[0];
    let b = before.nodes[0];
    assert_eq!(a.id, b.id);
    assert_eq!(a.frequency_hz, b.frequency_hz);
    assert_eq!(a.gain_db, b.gain_db);
    assert!(a.q > b.q && a.q <= 18.0);
    assert_eq!(
        EqState::decode(&after.encode().unwrap()).unwrap(),
        after,
        "current native state roundtrip"
    );
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == after
    });
    let _temp_file = crate::test_temp::TestTempFile::new("hex-eq-command-q", "hex");
    let path = _temp_file.path().to_path_buf();
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::SaveNew(path.clone())))
    });
    pump_until(&editor, cx, |view| settled(view) && path.exists());
    let reopened = Service::new(48_000, 8, 8_000_000).unwrap();
    let _ = receive_service_event(&reopened);
    reopened.submit(Request::Open(path.clone())).unwrap();
    let event = receive_service_event(&reopened);
    assert!(event.error.is_none());
    assert_eq!(
        EqState::decode(event.state.project.device(device).unwrap().state()).unwrap(),
        after
    );
    std::fs::remove_file(path).unwrap();
}

#[gpui::test]
fn eq_command_bell_drag_escape_and_blur_restore_without_hover_or_click_edits(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device) = node_window(cx, 0.5);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let before = editor.read_with(cx, |view, _| read(view, device));
    let start = plot(&mut visual, device, 0.5, 0.5);
    let moved = plot(&mut visual, device, 0.6, 0.3);
    let command = Modifiers::command();
    let shift_command = Modifiers {
        shift: true,
        platform: true,
        ..Default::default()
    };
    visual.simulate_mouse_move(start, None, command);
    visual.simulate_click(start, shift_command);
    visual.run_until_parked();
    assert_eq!(editor.read_with(cx, |view, _| read(view, device)), before);
    for blur in [false, true] {
        visual.update(|window, _| window.activate_window());
        visual.simulate_mouse_down(start, MouseButton::Left, command);
        visual.simulate_mouse_move(moved, Some(MouseButton::Left), command);
        visual.run_until_parked();
        if blur {
            visual.update(|window, _| window.blur());
        } else {
            visual.simulate_keystrokes("escape");
        }
        visual.run_until_parked();
        visual.simulate_mouse_up(moved, MouseButton::Left, command);
        pump_until(&editor, cx, settled);
        assert_eq!(
            editor.read_with(cx, |view, _| read(view, device)),
            before,
            "cancel blur={blur}"
        );
    }
}

fn wheel(
    visual: &mut VisualTestContext,
    position: gpui::Point<gpui::Pixels>,
    delta: gpui::ScrollDelta,
    phase: gpui::TouchPhase,
    inverted: bool,
) {
    visual.simulate_event(gpui::ScrollWheelEvent {
        position,
        delta,
        touch_phase: phase,
        modifiers: Modifiers::shift(),
        direction_inverted_from_device: inverted,
        ..Default::default()
    });
    visual.run_until_parked();
}
fn end_wheel(visual: &mut VisualTestContext, position: gpui::Point<gpui::Pixels>) {
    wheel(
        visual,
        position,
        gpui::ScrollDelta::default(),
        gpui::TouchPhase::Ended,
        false,
    );
}

#[gpui::test]
fn eq_cut_wheel_fractional_coalescing_preserves_other_fields_and_one_history_entry(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let before = editor.read_with(cx, |view, _| read(view, device));
    let position = plot(&mut visual, device, 0.02, 0.5);
    for index in 0..12 {
        wheel(
            &mut visual,
            position,
            gpui::ScrollDelta::Pixels(point(px(0.0), px(4.0))),
            if index == 0 {
                gpui::TouchPhase::Started
            } else {
                gpui::TouchPhase::Moved
            },
            false,
        );
        if index == 6 {
            visual.simulate_mouse_move(
                position + point(px(1.0), px(1.0)),
                None,
                Modifiers::default(),
            );
            visual.run_until_parked();
        }
        if index < 5 {
            assert_eq!(
                editor.read_with(cx, |view, _| read(view, device)),
                before,
                "fractional movement is not an edit"
            );
        }
    }
    end_wheel(&mut visual, position);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[0].slope == 2
    });
    let mut expected = before.clone();
    expected.nodes[0].slope = 2;
    assert_eq!(editor.read_with(cx, |view, _| read(view, device)), expected);
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == expected
    });
}

#[gpui::test]
fn eq_cut_wheel_clamps_and_reverses_immediately_with_single_natural_direction_mapping(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let before = editor.read_with(cx, |view, _| read(view, device));
    let position = plot(&mut visual, device, 0.02, 0.5);
    wheel(
        &mut visual,
        position,
        gpui::ScrollDelta::Lines(point(0.0, 8.0)),
        gpui::TouchPhase::Started,
        false,
    );
    wheel(
        &mut visual,
        position,
        gpui::ScrollDelta::Lines(point(0.0, -1.0)),
        gpui::TouchPhase::Moved,
        false,
    );
    end_wheel(&mut visual, position);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[0].slope == 2
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
    // The platform inverted this raw delta; physical up is still +one slope.
    wheel(
        &mut visual,
        position,
        gpui::ScrollDelta::Lines(point(0.0, -1.0)),
        gpui::TouchPhase::Started,
        true,
    );
    end_wheel(&mut visual, position);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[0].slope == 1
    });
}

#[gpui::test]
fn eq_cut_wheel_escape_restores_and_mouse_wheel_quiet_commits_without_end_event(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let before = editor.read_with(cx, |view, _| read(view, device));
    let position = plot(&mut visual, device, 0.02, 0.5);
    wheel(
        &mut visual,
        position,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Started,
        false,
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    pump_until(&editor, cx, settled);
    assert_eq!(editor.read_with(cx, |view, _| read(view, device)), before);
    wheel(
        &mut visual,
        position,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Moved,
        false,
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    visual.run_until_parked();
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[0].slope == 1
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
}

#[gpui::test]
fn eq_wheel_changes_only_bell_q(cx: &mut TestAppContext) {
    check_q_wheel(cx, 0.5, false);
}

#[gpui::test]
fn eq_shift_switches_from_q_to_a_separate_cut_edit(cx: &mut TestAppContext) {
    check_q_wheel(cx, 0.02, true);
}

fn check_q_wheel(cx: &mut TestAppContext, x: f32, switch_to_slope: bool) {
    let (handle, editor, _root, device) = node_window(cx, x);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let before = editor.read_with(cx, |view, _| read(view, device));
    let position = plot(&mut visual, device, x, 0.5);
    visual.simulate_event(gpui::ScrollWheelEvent {
        position,
        delta: gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        touch_phase: gpui::TouchPhase::Started,
        ..Default::default()
    });
    visual.run_until_parked();
    if switch_to_slope {
        // macOS may report Shift-wheel on the horizontal axis.
        wheel(
            &mut visual,
            position,
            gpui::ScrollDelta::Lines(point(1.0, 0.0)),
            gpui::TouchPhase::Moved,
            false,
        );
    }
    end_wheel(&mut visual, position);
    pump_until(&editor, cx, settled);
    let after = editor.read_with(cx, |view, _| read(view, device));
    let mut expected = before.clone();
    assert!(after.nodes[0].q > before.nodes[0].q);
    expected.nodes[0].q = after.nodes[0].q;
    if switch_to_slope {
        expected.nodes[0].slope = 1;
        assert_eq!(after, expected);
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, settled);
        expected.nodes[0].slope = 0;
    }
    assert_eq!(editor.read_with(cx, |view, _| read(view, device)), expected);
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
}

#[gpui::test]
fn eq_shift_wheel_over_bell_or_blank_does_not_edit(cx: &mut TestAppContext) {
    let (handle, editor, _root, device) = node_window(cx, 0.5);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let before = editor.read_with(cx, |view, _| view.state.as_ref().unwrap().project.clone());
    for x in [0.5, 0.8] {
        let position = plot(&mut visual, device, x, 0.5);
        wheel(
            &mut visual,
            position,
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Started,
            false,
        );
        end_wheel(&mut visual, position);
    }
    assert_eq!(
        editor.read_with(cx, |view, _| view.state.as_ref().unwrap().project.clone()),
        before
    );
    assert!(editor.read_with(cx, |view, _| view.device_panel.gesture.snapshot().is_none()));
}

#[gpui::test]
fn eq_old_scroll_stream_cannot_finish_or_rebind_a_new_same_node_gesture(cx: &mut TestAppContext) {
    use hex_widgets::{ResponseGraphScrollEvent as Event, ResponseGraphScrollPhase as Phase};
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let graph = editor.read_with(cx, |view, _| eq_panel::graph_for_test(view, device));
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::<Event>::new()));
    let captured = events.clone();
    let _subscription = graph.update(cx, |_, cx| {
        cx.subscribe(&graph, move |_, _, event: &Event, _| {
            captured.borrow_mut().push(*event)
        })
    });
    let position = plot(&mut visual, device, 0.02, 0.5);
    wheel(
        &mut visual,
        position,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Started,
        false,
    );
    let old = events
        .borrow()
        .iter()
        .find(|event| event.phase == Phase::Change)
        .copied()
        .unwrap();
    end_wheel(&mut visual, position);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[0].slope == 1
    });
    wheel(
        &mut visual,
        position,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Started,
        false,
    );
    let key = editor.read_with(cx, |view, _| {
        view.device_panel.gesture.snapshot().unwrap().key
    });
    graph.update(cx, |_, cx| {
        cx.emit(Event {
            phase: Phase::Commit,
            steps: -3,
            ..old
        })
    });
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.device_panel.gesture.snapshot().unwrap().key,
            key,
            "a delayed terminal from the previous stream cannot finish the new key"
        )
    });
    end_wheel(&mut visual, position);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[0].slope == 2
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[0].slope == 1
    });
}

#[gpui::test]
fn eq_cut_wheel_preserves_modified_input_and_active_numeric_text_focus(cx: &mut TestAppContext) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let before = editor.read_with(cx, |view, _| read(view, device));
    let position = plot(&mut visual, device, 0.02, 0.5);
    for modifiers in [
        Modifiers {
            alt: true,
            ..Default::default()
        },
        Modifiers {
            platform: true,
            ..Default::default()
        },
        Modifiers {
            control: true,
            ..Default::default()
        },
        Modifiers {
            shift: true,
            alt: true,
            ..Default::default()
        },
    ] {
        visual.simulate_event(gpui::ScrollWheelEvent {
            position,
            delta: gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            modifiers,
            ..Default::default()
        });
        visual.run_until_parked();
    }
    assert_eq!(editor.read_with(cx, |view, _| read(view, device)), before);
    let q = before.nodes[0]
        .id
        .parameter(hex_devices::eq::NodeParameter::Q)
        .unwrap();
    enter_typed_value(&mut visual, device, q, "3");
    visual.run_until_parked();
    wheel(
        &mut visual,
        position,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Started,
        false,
    );
    end_wheel(&mut visual, position);
    editor.read_with(cx, |view, app| {
        assert!(
            matches!(view.device_panel.controls.get(&ParameterKey{device,parameter:q}),
            Some(ParameterControl::Float{entity,..}) if entity.read(app).is_editing()),
            "wheel cannot steal typed focus"
        );
        assert_eq!(read(view, device), before);
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    pump_until(&editor, cx, settled);
    assert_eq!(editor.read_with(cx, |view, _| read(view, device)), before);
}

#[gpui::test]
fn eq_two_cut_nodes_scroll_their_stable_parameters_and_preserve_other_nodes(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let right = plot(&mut visual, device, 0.98, 0.5);
    eq_double_click(&mut visual, right);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes.len() == 2
    });
    let before = editor.read_with(cx, |view, _| read(view, device));
    for (index, x) in [0.02, 0.98].into_iter().enumerate() {
        let position = plot(&mut visual, device, x, 0.5);
        wheel(
            &mut visual,
            position,
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Started,
            false,
        );
        end_wheel(&mut visual, position);
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device).nodes[index].slope == 1
        });
        let mut expected = before.clone();
        for node in expected.nodes.iter_mut().take(index + 1) {
            node.slope = 1;
        }
        assert_eq!(editor.read_with(cx, |view, _| read(view, device)), expected);
    }
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[1].slope == 0
    });
    assert_eq!(
        editor.read_with(cx, |view, _| read(view, device).nodes[0].slope),
        1
    );
}

#[gpui::test]
fn eq_consumed_cut_wheel_cannot_scroll_the_outer_chain(cx: &mut TestAppContext) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(880.0), px(650.0)));
    visual.run_until_parked();
    editor.update(cx, |view, cx| {
        let scroll = &view.device_panel.chain_window.scroll;
        assert!(
            scroll.max_offset().width > px(0.0),
            "fixture must actually have scrollable overflow"
        );
        scroll.set_offset(point(-scroll.max_offset().width / 2.0, px(0.0)));
        cx.notify();
    });
    visual.run_until_parked();
    let before = editor.read_with(cx, |view, _| view.device_panel.chain_window.scroll.offset());
    let position = plot(&mut visual, device, 0.02, 0.5);
    wheel(
        &mut visual,
        position,
        gpui::ScrollDelta::Pixels(point(px(-48.0), px(24.0))),
        gpui::TouchPhase::Started,
        false,
    );
    end_wheel(&mut visual, position);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[0].slope == 1
    });
    assert_eq!(
        editor.read_with(cx, |view, _| view.device_panel.chain_window.scroll.offset()),
        before,
        "consumed diagonal parameter wheel must not move the outer chain"
    );
}

#[gpui::test]
fn eq_command_drag_refused_begin_preserves_the_other_canonical_gesture_key(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device) = node_window(cx, 0.5);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let before = editor.read_with(cx, |view, _| read(view, device));
    let key = editor.update(cx, |view, _| {
        view.begin_device_gesture(
            hex_session::device_gesture::GestureTarget::DeviceParameter {
                device,
                parameter: hex_devices::eq::OUTPUT_GAIN,
            },
            ParameterValue::Float(before.output_gain),
        )
        .unwrap();
        view.device_panel.gesture.snapshot().unwrap().key
    });
    let start = plot(&mut visual, device, 0.5, 0.5);
    let moved = plot(&mut visual, device, 0.7, 0.8);
    let command = Modifiers::command();
    visual.simulate_mouse_down(start, MouseButton::Left, command);
    visual.simulate_mouse_move(moved, Some(MouseButton::Left), command);
    visual.simulate_mouse_up(moved, MouseButton::Left, command);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.device_panel.gesture.snapshot().unwrap().key, key);
        assert_eq!(read(view, device), before);
        assert!(
            view.device_panel.pending_values.is_empty(),
            "refused physical stream cannot echo Q values"
        );
    });
    editor.update(cx, |view, _| view.cancel_device_gesture().unwrap());
    pump_until(&editor, cx, settled);
    assert_eq!(editor.read_with(cx, |view, _| read(view, device)), before);
}

#[gpui::test]
fn eq_review_command_q_moves_both_ways_at_both_gain_boundaries(cx: &mut TestAppContext) {
    let mut completed = 0;
    for gain in [-24.0_f32, 24.0] {
        // Native text selection is strict before the first window of each app.
        // Gain variants must not reuse a context with earlier open windows.
        let cx = &mut cx.new_app();
        cx.update(hex_widgets::bind_numeric_control_keys);
        eprintln!("EQ relative-Q boundary variant: gain={gain}");
        let (handle, editor, _root, device) = node_window(cx, 0.5);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let id = editor.read_with(cx, |view, _| read(view, device).nodes[0].id);
        let gain_parameter = id.parameter(hex_devices::eq::NodeParameter::Gain).unwrap();
        enter_typed_value(&mut visual, device, gain_parameter, &gain.to_string());
        visual.simulate_keystrokes("enter");
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device).nodes[0].gain_db == gain
        });
        for pixels in [-24.0_f32, 24.0] {
            visual.run_until_parked();
            let before = editor.read_with(cx, |view, _| read(view, device));
            // Hit the visible half of a boundary node inside the plot: the
            // bottom/right rectangle edge itself is deliberately exclusive.
            let start = plot(
                &mut visual,
                device,
                0.5,
                ((gain + 24.0) / 48.0).clamp(0.001, 0.999),
            );
            let moved = start + point(px(0.0), px(pixels));
            let command = Modifiers::command();
            visual.simulate_mouse_down(start, MouseButton::Left, command);
            visual.simulate_mouse_move(moved, Some(MouseButton::Left), command);
            visual.simulate_mouse_up(moved, MouseButton::Left, command);
            visual.run_until_parked();
            pump_until(&editor, cx, settled);
            let after = editor.read_with(cx, |view, _| read(view, device));
            let a = after.nodes[0];
            let b = before.nodes[0];
            assert_eq!(a.id, b.id);
            assert_eq!(a.frequency_hz, b.frequency_hz);
            assert_eq!(a.gain_db, gain);
            assert!(
                if pixels < 0.0 { a.q > b.q } else { a.q < b.q },
                "gain{gain}, pointerdy{pixels}: Q{} -> {}",
                b.q,
                a.q
            );
            assert!((0.1..=18.0).contains(&a.q));
            editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
            pump_until(&editor, cx, |view| {
                settled(view) && read(view, device) == before
            });
            editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
            pump_until(&editor, cx, |view| {
                settled(view) && read(view, device) == after
            });
            editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
            pump_until(&editor, cx, |view| {
                settled(view) && read(view, device) == before
            });
        }
        completed += 1;
    }
    assert_eq!(
        completed, 2,
        "both gain boundaries completed both drag directions"
    );
}

#[gpui::test]
fn eq_review_horizontal_cut_wheel_bubbles_while_fractional_vertical_still_coalesces(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(880.0), px(650.0)));
    visual.run_until_parked();
    editor.update(cx, |view, cx| {
        let scroll = &view.device_panel.chain_window.scroll;
        assert!(scroll.max_offset().width > px(0.0));
        scroll.set_offset(point(-scroll.max_offset().width / 2.0, px(0.0)));
        cx.notify();
    });
    visual.run_until_parked();
    let position = plot(&mut visual, device, 0.02, 0.5);
    let before = editor.read_with(cx, |view, _| read(view, device));
    let offset = editor.read_with(cx, |view, _| view.device_panel.chain_window.scroll.offset());
    visual.simulate_event(gpui::ScrollWheelEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(point(px(-24.0), px(0.0))),
        ..Default::default()
    });
    visual.run_until_parked();
    let moved = editor.read_with(cx, |view, _| view.device_panel.chain_window.scroll.offset());
    assert_ne!(
        moved, offset,
        "horizontal-only cut hover must reach the real outer chain"
    );
    assert_eq!(editor.read_with(cx, |view, _| read(view, device)), before);
    assert!(editor.read_with(cx, |view, _| view.device_panel.gesture.snapshot().is_none()));
    let position = plot(&mut visual, device, 0.02, 0.5);
    visual.simulate_event(gpui::ScrollWheelEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(point(px(-24.0), px(0.0))),
        touch_phase: gpui::TouchPhase::Moved,
        is_momentum: true,
        ..Default::default()
    });
    visual.run_until_parked();
    let momentum_offset =
        editor.read_with(cx, |view, _| view.device_panel.chain_window.scroll.offset());
    assert_ne!(
        momentum_offset, moved,
        "horizontal momentum bubbles to outer chain"
    );
    assert_eq!(editor.read_with(cx, |view, _| read(view, device)), before);
    assert!(editor.read_with(cx, |view, _| view.device_panel.gesture.snapshot().is_none()));
    let moved = momentum_offset;
    // Re-resolve the actual moved plot. Fractional vertical intent remains owned,
    // even while no complete slope step has yet been accumulated.
    let position = plot(&mut visual, device, 0.02, 0.5);
    for i in 0..6 {
        wheel(
            &mut visual,
            position,
            gpui::ScrollDelta::Pixels(point(px(0.0), px(4.0))),
            if i == 0 {
                gpui::TouchPhase::Started
            } else {
                gpui::TouchPhase::Moved
            },
            false,
        );
        assert_eq!(
            editor.read_with(cx, |view, _| view.device_panel.chain_window.scroll.offset()),
            moved
        );
        if i < 5 {
            assert_eq!(editor.read_with(cx, |view, _| read(view, device)), before);
        }
    }
    end_wheel(&mut visual, position);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[0].slope == 1
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
}

#[gpui::test]
fn eq_review_command_q_reaches_real_bounds_with_captured_outside_plot_drag(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device) = node_window(cx, 0.5);
    let mut visual = VisualTestContext::from_window(handle, cx);
    for (delta, q) in [(-400.0_f32, 18.0_f32), (400.0, 0.1)] {
        visual.run_until_parked();
        let before = editor.read_with(cx, |view, _| read(view, device));
        let start = plot(&mut visual, device, 0.5, 0.5);
        // A captured pointer may leave the plot/window. Its displacement must
        // remain independent of the bounded frequency/gain display coordinates.
        let moved = start + point(px(0.0), px(delta));
        let command = Modifiers::command();
        visual.simulate_mouse_down(start, MouseButton::Left, command);
        visual.simulate_mouse_move(moved, Some(MouseButton::Left), command);
        visual.simulate_mouse_up(moved, MouseButton::Left, command);
        visual.run_until_parked();
        pump_until(&editor, cx, settled);
        let after = editor.read_with(cx, |view, _| read(view, device));
        assert_eq!(after.nodes[0].q, q, "captured displacement{delta}");
        assert_eq!(after.nodes[0].frequency_hz, before.nodes[0].frequency_hz);
        assert_eq!(after.nodes[0].gain_db, before.nodes[0].gain_db);
        assert_eq!(after.nodes[0].id, before.nodes[0].id);
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device) == before
        });
    }
}

#[gpui::test]
fn eq_review_physical_end_then_momentum_never_restarts_slope_history(cx: &mut TestAppContext) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let position = plot(&mut visual, device, 0.02, 0.5);
    let before = editor.read_with(cx, |view, _| read(view, device));
    for phase in [gpui::TouchPhase::Started, gpui::TouchPhase::Moved] {
        wheel(
            &mut visual,
            position,
            gpui::ScrollDelta::Pixels(point(px(0.0), px(12.0))),
            phase,
            false,
        );
    }
    let physical_key = editor.read_with(cx, |view, _| {
        view.device_panel.gesture.snapshot().unwrap().key
    });
    for phase in [gpui::TouchPhase::Moved, gpui::TouchPhase::Ended] {
        visual.simulate_event(gpui::ScrollWheelEvent {
            position,
            delta: gpui::ScrollDelta::Lines(point(0.0, 2.0)),
            touch_phase: phase,
            is_momentum: true,
            ..Default::default()
        });
        visual.run_until_parked();
        editor.read_with(cx, |view, _| {
            assert_eq!(
                view.device_panel.gesture.snapshot().unwrap().key,
                physical_key,
                "a momentum phase cannot terminate/rebind the physical key"
            );
        });
    }
    end_wheel(&mut visual, position);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[0].slope == 1
    });
    let after = editor.read_with(cx, |view, _| read(view, device));
    for phase in [gpui::TouchPhase::Moved, gpui::TouchPhase::Ended] {
        visual.simulate_event(gpui::ScrollWheelEvent {
            position,
            delta: gpui::ScrollDelta::Lines(point(0.0, 2.0)),
            touch_phase: phase,
            is_momentum: true,
            ..Default::default()
        });
        visual.run_until_parked();
        editor.read_with(cx, |view, _| {
            assert_eq!(read(view, device), after, "inertia phase={phase:?}");
            assert!(
                view.device_panel.gesture.snapshot().is_none(),
                "inertia cannot allocate a second gesture"
            );
        });
    }
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == after
    });
    // A deliberate mouse wheel has no physical Started phase. It must remain
    // usable immediately after inertia, without a guessed timeout or phase.
    wheel(
        &mut visual,
        position,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Moved,
        false,
    );
    end_wheel(&mut visual, position);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[0].slope == 2
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == after
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
}

#[gpui::test]
fn eq_review_nearest_unsupported_node_blocks_nearby_cut_and_bubbles(cx: &mut TestAppContext) {
    let mut completed = 0;
    for kind in [
        hex_devices::eq::NodeKind::Bell,
        hex_devices::eq::NodeKind::Notch,
    ] {
        let cx = &mut cx.new_app();
        let (handle, editor, _root, device) = node_window(cx, 0.02);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let bell = plot(&mut visual, device, 0.5, 0.5);
        eq_double_click(&mut visual, bell);
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device).nodes.len() == 2
        });
        visual.simulate_resize(size(px(880.0), px(650.0)));
        visual.run_until_parked();
        // Keep the graph's test points visible in the horizontally scrolled chain.
        editor.update(cx, |view, cx| {
            let scroll = &view.device_panel.chain_window.scroll;
            assert!(scroll.max_offset().width > px(48.0));
            scroll.set_offset(point(-scroll.max_offset().width / 2.0, px(0.0)));
            cx.notify();
        });
        visual.run_until_parked();
        let left = plot(&mut visual, device, 0.02, 0.5);
        let middle = plot(&mut visual, device, 0.5, 0.5);
        let width = f32::from(middle.x - left.x) / 0.48;
        let frequency = 20.0 * 1000.0_f32.powf(0.02 + 4.0 / width);
        let cut_q = editor.read_with(cx, |view, _| read(view, device).nodes[0].q);
        let id = editor.read_with(cx, |view, _| read(view, device).nodes[1].id);
        for (parameter, value) in [
            (
                hex_devices::eq::NodeParameter::Kind,
                ParameterValue::Choice(kind as u32),
            ),
            (
                hex_devices::eq::NodeParameter::Frequency,
                ParameterValue::Float(frequency),
            ),
            (
                hex_devices::eq::NodeParameter::Q,
                ParameterValue::Float(cut_q),
            ),
        ] {
            editor.update(cx, |view, _| {
                assert!(view.enqueue(Request::SetDeviceParameter {
                    device,
                    parameter: id.parameter(parameter).unwrap(),
                    value,
                }))
            });
            pump_until(&editor, cx, settled);
        }
        visual.run_until_parked();
        let before = editor.read_with(cx, |view, _| read(view, device));
        let cut_y = (before.nodes[0].q / 0.1).ln() / (18.0_f32 / 0.1).ln();
        // Align both real node heights: notch Q uses the cut axis; Bell gain
        // defaults to zero, matching the node created at the plot midpoint.
        let x = (frequency / 20.0).ln() / 1000.0_f32.ln();
        let y = if kind == hex_devices::eq::NodeKind::Bell {
            0.5
        } else {
            cut_y
        };
        let position = plot(&mut visual, device, x, y);
        let cut_position = plot(&mut visual, device, 0.02, cut_y);
        let delta = position - cut_position;
        let distance = (f32::from(delta.x).powi(2) + f32::from(delta.y).powi(2)).sqrt();
        assert!(
            distance > 0.0 && distance < 8.0,
            "actual nodes must overlap hit radii: {distance}"
        );
        wheel(
            &mut visual,
            position,
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Started,
            false,
        );
        end_wheel(&mut visual, position);
        pump_until(&editor, cx, settled);
        assert_eq!(
            editor.read_with(cx, |view, _| read(view, device)),
            before,
            "nearest unsupported {kind:?} must not edit the obscured cut"
        );
        assert!(editor.read_with(cx, |view, _| view.device_panel.gesture.snapshot().is_none()));
        editor.update(cx, |view, cx| {
            let scroll = &view.device_panel.chain_window.scroll;
            assert!(scroll.max_offset().width > px(48.0));
            scroll.set_offset(point(-scroll.max_offset().width / 2.0, px(0.0)));
            cx.notify();
        });
        visual.run_until_parked();
        let position = plot(&mut visual, device, x, y);
        let offset = editor.read_with(cx, |view, _| view.device_panel.chain_window.scroll.offset());
        wheel(
            &mut visual,
            position,
            gpui::ScrollDelta::Pixels(point(px(-12.0), px(24.0))),
            gpui::TouchPhase::Moved,
            false,
        );
        assert_ne!(
            editor.read_with(cx, |view, _| view.device_panel.chain_window.scroll.offset()),
            offset,
            "unsupported nearest must bubble diagonal wheel to actual outer chain"
        );
        assert_eq!(editor.read_with(cx, |view, _| read(view, device)), before);
        // Reverse nearest ownership within the same overlap. An eligible cut
        // must still work even though an unsupported node is within its radius.
        let position = plot(&mut visual, device, 0.02, cut_y);
        wheel(
            &mut visual,
            position,
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Started,
            false,
        );
        end_wheel(&mut visual, position);
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device).nodes[0].slope == 1
        });
        let mut expected = before.clone();
        expected.nodes[0].slope = 1;
        assert_eq!(editor.read_with(cx, |view, _| read(view, device)), expected);
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device) == before
        });
        completed += 1;
    }
    assert_eq!(completed, 2, "both Bell and Notch overlap cases executed");
}

#[gpui::test]
fn eq_review_stream_boundary_wheel_outer_hits_but_not_blank_or_outside(cx: &mut TestAppContext) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let initial = editor.read_with(cx, |view, _| read(view, device));
    let mid_q = initial.nodes[0].q;
    for (frequency, q, x, y, outward) in [
        (20.0, mid_q, 0.0, 0.5, point(px(-4.0), px(0.0))),
        (20000.0, mid_q, 1.0, 0.5, point(px(4.0), px(0.0))),
        (
            initial.nodes[0].frequency_hz,
            0.1,
            0.02,
            0.0,
            point(px(0.0), px(4.0)),
        ),
        (
            initial.nodes[0].frequency_hz,
            18.0,
            0.02,
            1.0,
            point(px(0.0), px(-4.0)),
        ),
    ] {
        let mut before = initial.clone();
        before.nodes[0].frequency_hz = frequency;
        before.nodes[0].q = q;
        editor.update(cx, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device,
                    state: before.encode().unwrap()
                }
            ))))
        });
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device) == before
        });
        visual.run_until_parked();
        let center = plot(&mut visual, device, x, y);
        let hit = center + outward;
        wheel(
            &mut visual,
            hit,
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Started,
            false,
        );
        end_wheel(&mut visual, hit);
        pump_until(&editor, cx, settled);
        let mut expected = before.clone();
        expected.nodes[0].slope = 1;
        assert_eq!(
            editor.read_with(cx, |view, _| read(view, device)),
            expected,
            "outer visible half frequency{frequency}/q{q}"
        );
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device) == before
        });
        for outside in [
            center + outward.map(|value| value * 2.5),
            hit + point(px(24.0), px(24.0)),
        ] {
            wheel(
                &mut visual,
                outside,
                gpui::ScrollDelta::Lines(point(0.0, 1.0)),
                gpui::TouchPhase::Started,
                false,
            );
            end_wheel(&mut visual, outside);
            pump_until(&editor, cx, settled);
            assert_eq!(
                editor.read_with(cx, |view, _| read(view, device)),
                before,
                "blank/outside full radius must not clamp into node"
            );
        }
    }
}

#[gpui::test]
fn eq_review_stream_physical_pause_keeps_one_history_until_end_including_zero_start(
    cx: &mut TestAppContext,
) {
    let mut completed = 0;
    for zero_start in [false, true] {
        let cx = &mut cx.new_app();
        let (handle, editor, _root, device) = node_window(cx, 0.02);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let before = editor.read_with(cx, |view, _| read(view, device));
        let graph = editor.read_with(cx, |view, _| eq_panel::graph_for_test(view, device));
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::<
            hex_widgets::ResponseGraphScrollEvent,
        >::new()));
        let captured = events.clone();
        let _subscription = graph.update(cx, |_, cx| {
            cx.subscribe(
                &graph,
                move |_, _, event: &hex_widgets::ResponseGraphScrollEvent, _| {
                    captured.borrow_mut().push(*event)
                },
            )
        });
        let position = plot(&mut visual, device, 0.02, 0.5);
        wheel(
            &mut visual,
            position,
            gpui::ScrollDelta::Lines(point(0.0, if zero_start { 0.0 } else { 1.0 })),
            gpui::TouchPhase::Started,
            false,
        );
        if zero_start {
            assert!(editor.read_with(cx, |view, _| view.device_panel.gesture.snapshot().is_none()));
            assert!(
                events.borrow().is_empty(),
                "zeroY start must not begin/consume a parameter edit"
            );
        }
        wheel(
            &mut visual,
            position,
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Moved,
            false,
        );
        let first_slope: u8 = if zero_start { 1 } else { 2 };
        pump_until(&editor, cx, |view| {
            view.worker_requests_pending == 0
                && view.pending_requests.is_empty()
                && view
                    .device_panel
                    .gesture
                    .snapshot()
                    .is_some_and(|snapshot| {
                        snapshot.value == ParameterValue::Choice(u32::from(first_slope))
                    })
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        visual.run_until_parked();
        pump_until(&editor, cx, |view| {
            view.worker_requests_pending == 0
                && view.pending_requests.is_empty()
                && view.device_panel.gesture_barriers.is_empty()
        });
        assert!(
            editor.read_with(cx, |view, _| view.device_panel.gesture.snapshot().is_some()),
            "physical fingers still held after >250ms, zero_start={zero_start}"
        );
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|e| e.phase == hex_widgets::ResponseGraphScrollPhase::Commit)
                .count(),
            0
        );
        wheel(
            &mut visual,
            position,
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Moved,
            false,
        );
        end_wheel(&mut visual, position);
        pump_until(&editor, cx, settled);
        let after = editor.read_with(cx, |view, _| read(view, device));
        assert_eq!(after.nodes[0].slope, first_slope + 1);
        let events = events.borrow();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.phase == hex_widgets::ResponseGraphScrollPhase::Begin)
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| e.phase == hex_widgets::ResponseGraphScrollPhase::Commit)
                .count(),
            1
        );
        assert!(
            events
                .iter()
                .all(|event| event.gesture_id == events[0].gesture_id)
        );
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device) == before
        });
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device) == after
        });
        completed += 1;
    }
    assert_eq!(completed, 2);
}

#[gpui::test]
fn eq_review_stream_end_outside_graph_retires_key_and_keeps_next_wheel_history_separate(
    cx: &mut TestAppContext,
) {
    use gpui::Focusable;
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let before = editor.read_with(cx, |view, _| read(view, device));
    let graph = editor.read_with(cx, |view, _| eq_panel::graph_for_test(view, device));
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::<
        hex_widgets::ResponseGraphScrollEvent,
    >::new()));
    let captured = events.clone();
    let _subscription = graph.update(cx, |_, cx| {
        cx.subscribe(
            &graph,
            move |_, _, event: &hex_widgets::ResponseGraphScrollEvent, _| {
                captured.borrow_mut().push(*event)
            },
        )
    });
    let position = plot(&mut visual, device, 0.02, 0.5);
    wheel(
        &mut visual,
        position,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Started,
        false,
    );
    wheel(
        &mut visual,
        position,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Moved,
        false,
    );
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && view
                .device_panel
                .gesture
                .snapshot()
                .is_some_and(|snapshot| snapshot.value == ParameterValue::Choice(2))
    });
    let key = editor.read_with(cx, |view, _| {
        view.device_panel.gesture.snapshot().unwrap().key
    });
    assert!(visual.update(|window, cx| graph.read(cx).focus_handle(cx).is_focused(window)));
    let outside = visual
        .debug_bounds("session-scenes-header")
        .expect("actual other panel header")
        .center();
    let graph_bounds = visual
        .debug_bounds(selector("eq-response", device))
        .unwrap();
    assert!(!graph_bounds.contains(&outside));
    // No click, focus transition, fabricated graph callback or synthetic terminal:
    // ordinary GPUI hit testing now points at the separate Session panel.
    visual.simulate_mouse_move(outside, None, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.update(|window, cx| graph.read(cx).focus_handle(cx).is_focused(window)));
    assert_eq!(
        editor.read_with(cx, |view, _| view
            .device_panel
            .gesture
            .snapshot()
            .unwrap()
            .key),
        key
    );
    end_wheel(&mut visual, outside);
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && view.device_panel.gesture_barriers.is_empty()
    });
    eprintln!(
        "outside_graph_end graph={graph_bounds:?} outside={outside:?} phases={:?} active_key={:?}",
        events.borrow().iter().map(|e| e.phase).collect::<Vec<_>>(),
        editor.read_with(cx, |view, _| view
            .device_panel
            .gesture
            .snapshot()
            .map(|s| s.key))
    );
    assert!(
        editor.read_with(cx, |view, _| view.device_panel.gesture.snapshot().is_none()),
        "physical Ended over another panel must retire the original graph's key"
    );
    assert_eq!(
        events
            .borrow()
            .iter()
            .filter(|e| e.phase == hex_widgets::ResponseGraphScrollPhase::Commit)
            .count(),
        1
    );
    let after = editor.read_with(cx, |view, _| read(view, device));
    let mut expected = before.clone();
    expected.nodes[0].slope = 2;
    assert_eq!(after, expected);
    assert!(
        events
            .borrow()
            .iter()
            .all(|e| e.gesture_id == events.borrow()[0].gesture_id)
    );
    // Returning with a deliberate unphased wheel is a NEW gesture, with its
    // existing quiet fallback; two Undo/Redo steps prove the histories separate.
    visual.simulate_mouse_move(position, None, Modifiers::default());
    wheel(
        &mut visual,
        position,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Moved,
        false,
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    visual.run_until_parked();
    pump_until(&editor, cx, settled);
    let next = editor.read_with(cx, |view, _| read(view, device));
    expected.nodes[0].slope = 3;
    assert_eq!(next, expected);
    assert_eq!(
        events
            .borrow()
            .iter()
            .filter(|e| e.phase == hex_widgets::ResponseGraphScrollPhase::Begin)
            .count(),
        2
    );
    assert_eq!(
        events
            .borrow()
            .iter()
            .filter(|e| e.phase == hex_widgets::ResponseGraphScrollPhase::Commit)
            .count(),
        2
    );
    for expected in [&after, &before] {
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device) == *expected
        });
    }
    for expected in [&after, &next] {
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device) == *expected
        });
    }
}

#[gpui::test]
fn four_review_two_cuts_preserve_second_burst_while_real_first_ack_is_held(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let right = plot(&mut visual, device, 0.98, 0.5);
    eq_double_click(&mut visual, right);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes.len() == 2
    });
    let before = editor.read_with(cx, |view, _| read(view, device));
    let left = plot(&mut visual, device, 0.02, 0.5);
    let right = plot(&mut visual, device, 0.98, 0.5);
    wheel(
        &mut visual,
        left,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Started,
        false,
    );
    // The first-node Begin was pumped inline to the real Service; retain its actual
    // acknowledgement instead of calling tick/receive. Virtual time is unadvanced.
    editor.read_with(cx, |view, _| assert_eq!(view.worker_requests_pending, 1));
    let held = editor.read_with(cx, |view, _| receive_service_event(&view.service));
    assert!(held.error.is_none());
    assert!(held.gesture_ack.as_ref().is_some_and(|ack| ack.accepted));
    assert!(editor.read_with(cx, |view, _| view.worker_requests_pending > 0));
    wheel(
        &mut visual,
        right,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Moved,
        false,
    );
    end_wheel(&mut visual, right);
    eprintln!(
        "before releasing actual first ACK: {:?}",
        editor.read_with(cx, |view, _| view.device_panel.message.clone())
    );
    editor.update(cx, |view, _| {
        view.receive(held);
    });
    pump_until(&editor, cx, settled);
    let after = editor.read_with(cx, |view, _| read(view, device));
    eprintln!(
        "two-cut slopes before={:?} after={:?}",
        before.nodes.iter().map(|n| n.slope).collect::<Vec<_>>(),
        after.nodes.iter().map(|n| n.slope).collect::<Vec<_>>()
    );
    let mut expected = before.clone();
    expected.nodes[0].slope = 1;
    expected.nodes[1].slope = 1;
    assert_eq!(
        after, expected,
        "a consumed second-node burst must reach its own canonical parameter"
    );
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes[1].slope == 0
    });
    assert_eq!(
        editor.read_with(cx, |view, _| read(view, device).nodes[0].slope),
        1
    );
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
}

fn held_real_scroll_begin(editor: &gpui::Entity<EditorView>, cx: &mut TestAppContext) -> Event {
    editor.read_with(cx, |view, _| assert_eq!(view.worker_requests_pending, 1));
    let event = editor.read_with(cx, |view, _| receive_service_event(&view.service));
    assert!(event.error.is_none());
    assert!(event.gesture_ack.as_ref().is_some_and(
        |ack| ack.accepted && ack.phase == hex_session::device_gesture::GesturePhase::Begin
    ));
    event
}

#[gpui::test]
fn four_review_three_cut_fifo_and_return_to_a_use_installed_state_and_four_undos(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    for (x, count) in [(0.98, 2), (0.5, 3)] {
        let p = plot(&mut visual, device, x, 0.5);
        eq_double_click(&mut visual, p);
        pump_until(&editor, cx, |v| {
            settled(v) && read(v, device).nodes.len() == count
        });
    }
    let third = editor.read_with(cx, |v, _| read(v, device).nodes[2].id);
    editor.update(cx, |v, _| {
        assert!(
            v.enqueue(Request::SetDeviceParameter {
                device,
                parameter: third
                    .parameter(hex_devices::eq::NodeParameter::Kind)
                    .unwrap(),
                value: ParameterValue::Choice(hex_devices::eq::NodeKind::LowCut as u32),
            })
        )
    });
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    let before = editor.read_with(cx, |v, _| read(v, device));
    let a = plot(&mut visual, device, 0.02, 0.5);
    let b = plot(&mut visual, device, 0.98, 0.5);
    let c_y = (before.nodes[2].q / 0.1).ln() / (18.0_f32 / 0.1).ln();
    let c = plot(&mut visual, device, 0.5, c_y);
    wheel(
        &mut visual,
        a,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Started,
        false,
    );
    let held = held_real_scroll_begin(&editor, cx);
    for p in [b, c, a] {
        wheel(
            &mut visual,
            p,
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Moved,
            false,
        );
    }
    end_wheel(&mut visual, a);
    assert_eq!(
        editor.read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device)),
        (3, true)
    );
    assert_eq!(editor.read_with(cx, |v, _| read(v, device)), before);
    editor.update(cx, |v, _| {
        v.receive(held);
    });
    let mut expected = before.clone();
    expected.nodes[0].slope = 2;
    expected.nodes[1].slope = 1;
    expected.nodes[2].slope = 1;
    pump_until(&editor, cx, |v| settled(v) && read(v, device) == expected);
    assert_eq!(
        editor.read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device)),
        (0, false)
    );
    let after = expected.clone();
    for index in [0, 2, 1, 0] {
        expected.nodes[index].slope -= 1;
        editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
        pump_until(&editor, cx, |v| settled(v) && read(v, device) == expected);
    }
    assert_eq!(expected, before);
    for _ in 0..4 {
        editor.update(cx, |v, _| assert!(v.enqueue(Request::Redo)));
        pump_until(&editor, cx, settled);
    }
    assert_eq!(editor.read_with(cx, |v, _| read(v, device)), after);
}

#[gpui::test]
fn four_review_queued_saturation_keeps_reversal_before_and_after_replay(cx: &mut TestAppContext) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let b = plot(&mut visual, device, 0.98, 0.5);
    eq_double_click(&mut visual, b);
    pump_until(&editor, cx, |v| {
        settled(v) && read(v, device).nodes.len() == 2
    });
    visual.run_until_parked();
    let before = editor.read_with(cx, |v, _| read(v, device));
    let a = plot(&mut visual, device, 0.02, 0.5);
    let b = plot(&mut visual, device, 0.98, 0.5);
    wheel(
        &mut visual,
        a,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Started,
        false,
    );
    let held = held_real_scroll_begin(&editor, cx);
    wheel(
        &mut visual,
        b,
        gpui::ScrollDelta::Lines(point(0.0, 10.0)),
        gpui::TouchPhase::Moved,
        false,
    );
    wheel(
        &mut visual,
        b,
        gpui::ScrollDelta::Lines(point(0.0, -1.0)),
        gpui::TouchPhase::Moved,
        false,
    );
    assert_eq!(
        editor.read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device)),
        (1, true)
    );
    editor.update(cx, |v, _| {
        v.receive(held);
    });
    // Do not end physical B yet: replay must continue the SAME stream and
    // preserve its original cumulative steps when subsequent input arrives.
    pump_until(&editor, cx, |v| {
        v.worker_requests_pending == 0
            && v.device_panel
                .gesture
                .snapshot()
                .is_some_and(|s| s.value == ParameterValue::Choice(2))
    });
    wheel(
        &mut visual,
        b,
        gpui::ScrollDelta::Lines(point(0.0, -1.0)),
        gpui::TouchPhase::Moved,
        false,
    );
    end_wheel(&mut visual, b);
    let mut expected = before.clone();
    expected.nodes[0].slope = 1;
    expected.nodes[1].slope = 1;
    pump_until(&editor, cx, |v| settled(v) && read(v, device) == expected);
    for index in [1, 0] {
        expected.nodes[index].slope = 0;
        editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
        pump_until(&editor, cx, |v| settled(v) && read(v, device) == expected);
    }
    assert_eq!(expected, before);
}

#[gpui::test]
fn four_review_cancel_and_later_blur_retire_queued_streams_without_committing_them(
    cx: &mut TestAppContext,
) {
    for blur_after_end in [false, true] {
        let cx = &mut cx.new_app();
        let (handle, editor, _root, device) = node_window(cx, 0.02);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let b = plot(&mut visual, device, 0.98, 0.5);
        eq_double_click(&mut visual, b);
        pump_until(&editor, cx, |v| {
            settled(v) && read(v, device).nodes.len() == 2
        });
        visual.run_until_parked();
        let before = editor.read_with(cx, |v, _| read(v, device));
        let a = plot(&mut visual, device, 0.02, 0.5);
        let b = plot(&mut visual, device, 0.98, 0.5);
        wheel(
            &mut visual,
            a,
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Started,
            false,
        );
        let held = held_real_scroll_begin(&editor, cx);
        wheel(
            &mut visual,
            b,
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Moved,
            false,
        );
        if blur_after_end {
            end_wheel(&mut visual, b);
            assert_eq!(
                editor.read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device)),
                (1, true)
            );
            visual.update(|window, _| window.blur());
        } else {
            visual.simulate_keystrokes("escape");
        }
        visual.run_until_parked();
        assert_eq!(
            editor
                .read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device))
                .0,
            0
        );
        editor.update(cx, |v, _| {
            v.receive(held);
        });
        let mut expected = before.clone();
        expected.nodes[0].slope = 1;
        pump_until(&editor, cx, |v| settled(v) && read(v, device) == expected);
        assert_eq!(
            editor.read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device)),
            (0, false)
        );
        editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
        pump_until(&editor, cx, |v| settled(v) && read(v, device) == before);
    }
}

#[gpui::test]
fn four_review_real_worker_refusal_and_context_changes_never_replay_stale_queue(
    cx: &mut TestAppContext,
) {
    for mode in ["remove", "project", "variant", "source"] {
        let cx = &mut cx.new_app();
        let (handle, editor, _root, device) = node_window(cx, 0.02);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let b = plot(&mut visual, device, 0.98, 0.5);
        eq_double_click(&mut visual, b);
        pump_until(&editor, cx, |v| {
            settled(v) && read(v, device).nodes.len() == 2
        });
        visual.run_until_parked();
        let before = editor.read_with(cx, |v, _| read(v, device));
        let a = plot(&mut visual, device, 0.02, 0.5);
        let b = plot(&mut visual, device, 0.98, 0.5);
        wheel(
            &mut visual,
            a,
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Started,
            false,
        );
        let held = held_real_scroll_begin(&editor, cx);
        wheel(
            &mut visual,
            b,
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Moved,
            false,
        );
        end_wheel(&mut visual, b);
        assert_eq!(
            editor.read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device)),
            (1, true)
        );
        let request = match mode {
            "remove" => Request::Edit(Command::from(hex_project::DeviceCommand::RemoveDevice(
                device,
            ))),
            "project" => Request::NewWithAudioMode {
                mode: hex_session::DocumentAudioMode::Resident,
                reservation: None,
            },
            "variant" => editor.read_with(cx, |v, _| Request::CompareDevice {
                owner: hex_session::service::preset::Owner {
                    project_generation: v.project_generation,
                    revision: v.state.as_ref().unwrap().revision,
                    device,
                    class: NativeDeviceClass::Effect,
                    type_id: hex_devices::eq::EQ_TYPE_ID,
                },
                expected: hex_project::DeviceVariant::A,
                action: hex_project::DeviceComparisonAction::Switch,
            }),
            "source" => Request::SetDeviceParameter {
                device,
                parameter: before.nodes[1]
                    .id
                    .parameter(hex_devices::eq::NodeParameter::Frequency)
                    .unwrap(),
                value: ParameterValue::Float(1000.0),
            },
            _ => unreachable!(),
        };
        // Actual external control-plane race: the real Service processes this
        // context change BEFORE the UI's now-released predecessor Commit.
        // No synthetic Event, ACK, preview, or canonical project is installed.
        editor.update(cx, |v, _| {
            v.service.submit(request).unwrap();
            v.receive(held);
            assert_eq!(v.worker_requests_pending, 1);
        });
        let changed = editor.read_with(cx, |v, _| receive_service_event(&v.service));
        assert!(
            changed.error.is_none(),
            "context {mode}: {:?}",
            changed.error
        );
        let mut expected = changed.state.project.clone();
        let mut expected_revision = changed.state.revision;
        match mode {
            "remove" => assert!(expected.device(device).is_none()),
            "project" => assert_eq!(expected.tracks().len(), 0),
            "variant" => assert_eq!(
                expected.device(device).unwrap().active_variant(),
                hex_project::DeviceVariant::B
            ),
            "source" => {
                let current = EqState::decode(expected.device(device).unwrap().state()).unwrap();
                assert_eq!(current.nodes[1].frequency_hz, 1000.0);
                assert_eq!(current.nodes[1].slope, 0);
            }
            _ => unreachable!(),
        }
        let refused = editor.read_with(cx, |v, _| receive_service_event(&v.service));
        assert!(refused.gesture_request);
        let ack = refused.gesture_ack.as_ref().unwrap();
        assert_eq!(ack.phase, hex_session::device_gesture::GesturePhase::Commit);
        eprintln!(
            "actual worker terminal {mode}: accepted={} reason={:?}",
            ack.accepted, ack.reason
        );
        if mode == "source" {
            // An unrelated parameter edit need not cancel the already-captured
            // A command. It MUST invalidate queued B, preserving both real
            // authored edits in their actual order without retargeting A.
            assert!(ack.accepted && ack.reason.is_none());
            let mut state = EqState::decode(expected.device(device).unwrap().state()).unwrap();
            state.nodes[0].slope = 1;
            let mut oracle = Editor::new(expected.as_ref().clone(), 2).unwrap();
            oracle
                .execute(Command::from(
                    hex_project::DeviceCommand::ReplaceDeviceState {
                        device,
                        state: state
                            .encode()
                            .unwrap()
                            .with_host_metadata_from(expected.device(device).unwrap().state())
                            .unwrap(),
                    },
                ))
                .unwrap();
            expected = Arc::new(oracle.project().clone());
            expected_revision += 1;
        } else {
            assert!(!ack.accepted && ack.reason.is_some());
        }
        assert_eq!(refused.state.project, expected);
        assert_eq!(refused.state.revision, expected_revision);
        editor.update(cx, |v, _| {
            v.receive(changed);
            v.receive(refused);
        });
        visual.run_until_parked();
        pump_until(&editor, cx, settled);
        editor.read_with(cx, |v, _| {
            assert_eq!(
                v.state.as_ref().unwrap().project,
                expected,
                "no stale successor authored for {mode}"
            );
            assert_eq!(v.state.as_ref().unwrap().revision, expected_revision);
            assert!(v.device_panel.gesture.snapshot().is_none());
            if v.state.as_ref().unwrap().project.device(device).is_some() {
                assert_eq!(eq_panel::queued_scrolls_for_test(v, device), (0, false));
                assert_eq!(read(v, device).nodes[1].slope, 0);
            }
        });
    }
}

#[gpui::test]
fn four_review_noop_predecessor_preserves_successor_and_does_not_add_history(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let b = plot(&mut visual, device, 0.98, 0.5);
    eq_double_click(&mut visual, b);
    pump_until(&editor, cx, |v| {
        settled(v) && read(v, device).nodes.len() == 2
    });
    visual.run_until_parked();
    let before = editor.read_with(cx, |v, _| read(v, device));
    let a = plot(&mut visual, device, 0.02, 0.5);
    let b = plot(&mut visual, device, 0.98, 0.5);
    wheel(
        &mut visual,
        a,
        gpui::ScrollDelta::Lines(point(0.0, 3.0)),
        gpui::TouchPhase::Started,
        false,
    );
    let held = held_real_scroll_begin(&editor, cx);
    for p in [b, a, b] {
        wheel(
            &mut visual,
            p,
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Moved,
            false,
        );
    }
    end_wheel(&mut visual, b);
    editor.update(cx, |v, _| {
        v.receive(held);
    });
    let mut expected = before.clone();
    expected.nodes[0].slope = 3;
    expected.nodes[1].slope = 2;
    pump_until(&editor, cx, |v| settled(v) && read(v, device) == expected);
    for (index, slope) in [(1, 1), (1, 0), (0, 0)] {
        expected.nodes[index].slope = slope;
        editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
        pump_until(&editor, cx, |v| settled(v) && read(v, device) == expected);
    }
    assert_eq!(
        expected, before,
        "the saturated A→A no-op must not add an extra history item"
    );
}

// This capacity oracle drains real FIFO edits, rather than benchmarking a full
// window repaint for every worker poll. Input and the settled result still paint.
fn pump_capacity_replay(
    editor: &gpui::Entity<EditorView>,
    cx: &mut TestAppContext,
    expected: &EqState,
    device: DeviceId,
) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        editor.update(cx, |view, cx| {
            view.tick(cx);
        });
        if editor.read_with(cx, |view, _| {
            settled(view) && read(view, device) == *expected
        }) {
            editor.update(cx, |_, cx| cx.notify());
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "capacity replay did not complete: {}",
            editor.read_with(cx, |view, _| format!(
                "worker={} queued={} gesture={:?} barriers={} error={:?} revision={:?}",
                view.worker_requests_pending,
                view.pending_requests.len(),
                view.device_panel.gesture.snapshot(),
                view.device_panel.gesture_barriers.len(),
                view.error,
                view.state.as_ref().map(|state| state.revision),
            ))
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[gpui::test]
fn four_review_stream_capacity_refuses_whole_new_burst_and_preserves_accepted_history(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let b = plot(&mut visual, device, 0.98, 0.5);
    eq_double_click(&mut visual, b);
    pump_until(&editor, cx, |v| {
        settled(v) && read(v, device).nodes.len() == 2
    });
    visual.run_until_parked();
    let before = editor.read_with(cx, |v, _| read(v, device));
    let a = plot(&mut visual, device, 0.02, 0.5);
    let b = plot(&mut visual, device, 0.98, 0.5);
    wheel(
        &mut visual,
        a,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Started,
        false,
    );
    let held = held_real_scroll_begin(&editor, cx);
    for index in 0..crate::editor::UI_REQUEST_CAPACITY {
        wheel(
            &mut visual,
            if index % 2 == 0 { b } else { a },
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Moved,
            false,
        );
    }
    assert_eq!(
        editor.read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device)),
        (crate::editor::UI_REQUEST_CAPACITY, true)
    );
    // A new negative B stream would measurably undo its saturated value if it
    // were partially admitted. Capacity must refuse it, not replace an older B.
    wheel(
        &mut visual,
        b,
        gpui::ScrollDelta::Lines(point(0.0, -1.0)),
        gpui::TouchPhase::Moved,
        false,
    );
    end_wheel(&mut visual, b);
    assert!(editor.read_with(cx, |v, _| {
        v.device_panel
            .message
            .as_deref()
            .is_some_and(|s| s.contains("too many pending node edits"))
    }));
    assert_eq!(
        editor.read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device)),
        (crate::editor::UI_REQUEST_CAPACITY, true)
    );
    assert_eq!(editor.read_with(cx, |v, _| read(v, device)), before);
    editor.update(cx, |v, _| {
        v.receive(held);
    });
    let mut expected = before.clone();
    expected.nodes[0].slope = 3;
    expected.nodes[1].slope = 3;
    pump_capacity_replay(&editor, cx, &expected, device);
    visual.run_until_parked();
    assert!(editor.read_with(cx, |v, _| settled(v) && read(v, device) == expected));
    assert_eq!(
        editor.read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device)),
        (0, false)
    );
    for index in [1, 0, 1, 0, 1, 0] {
        expected.nodes[index].slope -= 1;
        editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
        pump_until(&editor, cx, |v| settled(v) && read(v, device) == expected);
    }
    assert_eq!(
        expected, before,
        "only the six actual value changes add history"
    );
}

#[gpui::test]
fn four_review_stale_cancel_cannot_discard_a_newer_queued_stream(cx: &mut TestAppContext) {
    use hex_widgets::{ResponseGraphScrollEvent as Event, ResponseGraphScrollPhase as Phase};
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let b = plot(&mut visual, device, 0.98, 0.5);
    eq_double_click(&mut visual, b);
    pump_until(&editor, cx, |v| {
        settled(v) && read(v, device).nodes.len() == 2
    });
    visual.run_until_parked();
    let before = editor.read_with(cx, |v, _| read(v, device));
    let graph = editor.read_with(cx, |v, _| eq_panel::graph_for_test(v, device));
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::<Event>::new()));
    let captured = events.clone();
    let _subscription = graph.update(cx, |_, cx| {
        cx.subscribe(&graph, move |_, _, e: &Event, _| {
            captured.borrow_mut().push(*e)
        })
    });
    let a = plot(&mut visual, device, 0.02, 0.5);
    let b = plot(&mut visual, device, 0.98, 0.5);
    wheel(
        &mut visual,
        a,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Started,
        false,
    );
    let old = events
        .borrow()
        .iter()
        .find(|e| e.phase == Phase::Change)
        .copied()
        .unwrap();
    let held = held_real_scroll_begin(&editor, cx);
    wheel(
        &mut visual,
        b,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Moved,
        false,
    );
    end_wheel(&mut visual, b);
    // Controlled stale typed graph delivery, as in the existing stale-stream
    // regression. No worker acknowledgement is fabricated or replaced.
    graph.update(cx, |_, cx| {
        cx.emit(Event {
            phase: Phase::Cancel,
            ..old
        });
        cx.emit(Event {
            phase: Phase::Begin,
            steps: 0,
            ..old
        });
    });
    visual.run_until_parked();
    assert_eq!(
        editor.read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device)),
        (1, true)
    );
    editor.update(cx, |v, _| {
        v.receive(held);
    });
    let mut expected = before.clone();
    expected.nodes[0].slope = 1;
    expected.nodes[1].slope = 1;
    pump_until(&editor, cx, |v| settled(v) && read(v, device) == expected);
    for index in [1, 0] {
        expected.nodes[index].slope = 0;
        editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
        pump_until(&editor, cx, |v| settled(v) && read(v, device) == expected);
    }
}

#[gpui::test]
fn four_review_escape_on_refused_overflow_stream_cancels_only_queued_context(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let b = plot(&mut visual, device, 0.98, 0.5);
    eq_double_click(&mut visual, b);
    pump_until(&editor, cx, |v| {
        settled(v) && read(v, device).nodes.len() == 2
    });
    visual.run_until_parked();
    let before = editor.read_with(cx, |v, _| read(v, device));
    let a = plot(&mut visual, device, 0.02, 0.5);
    let b = plot(&mut visual, device, 0.98, 0.5);
    wheel(
        &mut visual,
        a,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Started,
        false,
    );
    let held = held_real_scroll_begin(&editor, cx);
    for index in 0..=crate::editor::UI_REQUEST_CAPACITY {
        wheel(
            &mut visual,
            if index % 2 == 0 { b } else { a },
            gpui::ScrollDelta::Lines(point(0.0, 1.0)),
            gpui::TouchPhase::Moved,
            false,
        );
    }
    assert_eq!(
        editor.read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device)),
        (crate::editor::UI_REQUEST_CAPACITY, true)
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_eq!(
        editor
            .read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device))
            .0,
        0
    );
    editor.update(cx, |v, _| {
        v.receive(held);
    });
    let mut expected = before.clone();
    expected.nodes[0].slope = 1;
    pump_until(&editor, cx, |v| settled(v) && read(v, device) == expected);
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    pump_until(&editor, cx, |v| settled(v) && read(v, device) == before);
}

#[gpui::test]
fn four_review_blurred_queue_cannot_readmit_a_late_old_begin(cx: &mut TestAppContext) {
    use hex_widgets::{ResponseGraphScrollEvent as Event, ResponseGraphScrollPhase as Phase};
    let (handle, editor, _root, device) = node_window(cx, 0.02);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let b = plot(&mut visual, device, 0.98, 0.5);
    eq_double_click(&mut visual, b);
    pump_until(&editor, cx, |v| {
        settled(v) && read(v, device).nodes.len() == 2
    });
    visual.run_until_parked();
    let before = editor.read_with(cx, |v, _| read(v, device));
    let graph = editor.read_with(cx, |v, _| eq_panel::graph_for_test(v, device));
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::<Event>::new()));
    let captured = events.clone();
    let _subscription = graph.update(cx, |_, cx| {
        cx.subscribe(&graph, move |_, _, e: &Event, _| {
            captured.borrow_mut().push(*e)
        })
    });
    let a = plot(&mut visual, device, 0.02, 0.5);
    let b = plot(&mut visual, device, 0.98, 0.5);
    wheel(
        &mut visual,
        a,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Started,
        false,
    );
    let old = events
        .borrow()
        .iter()
        .find(|e| e.phase == Phase::Begin)
        .copied()
        .unwrap();
    let held = held_real_scroll_begin(&editor, cx);
    wheel(
        &mut visual,
        b,
        gpui::ScrollDelta::Lines(point(0.0, 1.0)),
        gpui::TouchPhase::Moved,
        false,
    );
    end_wheel(&mut visual, b);
    visual.update(|window, _| window.blur());
    visual.run_until_parked();
    assert_eq!(
        editor.read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device)),
        (0, true)
    );
    // Controlled stale typed delivery after the real blur, using the actual old
    // graph identity. Clearing intent must not reset its monotonic watermark.
    graph.update(cx, |_, cx| cx.emit(old));
    visual.run_until_parked();
    assert_eq!(
        editor.read_with(cx, |v, _| eq_panel::queued_scrolls_for_test(v, device)),
        (0, true)
    );
    editor.update(cx, |v, _| {
        v.receive(held);
    });
    let mut expected = before.clone();
    expected.nodes[0].slope = 1;
    pump_until(&editor, cx, |v| settled(v) && read(v, device) == expected);
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    pump_until(&editor, cx, |v| settled(v) && read(v, device) == before);
}

#[gpui::test]
fn eq_overlay_history_shortcuts_restore_the_whole_node_drag(cx: &mut TestAppContext) {
    let directory = super::device_comparison_tests::Directory::new();
    let (service, state, track, device) = fixture();
    let (handle, editor) = directory.hosted_window(cx, service, state, track, None);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.simulate_resize(size(px(1600.0), px(800.0)));
    visual.run_until_parked();
    let start = plot(&mut visual, device, 0.5, 0.5);
    eq_double_click(&mut visual, start);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes.len() == 1
    });
    let before = editor.read_with(cx, |view, _| read(view, device));
    let end = plot(&mut visual, device, 0.65, 0.72);
    let modifiers = Modifiers::default();
    visual.simulate_mouse_down(start, MouseButton::Left, modifiers);
    visual.simulate_mouse_move(end, Some(MouseButton::Left), modifiers);
    visual.simulate_mouse_up(end, MouseButton::Left, modifiers);
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    let after = editor.read_with(cx, |view, _| {
        assert!(view.uses_sibling_playback_overlay());
        read(view, device)
    });
    assert_ne!(before, after);

    for (shortcut, expected) in [("cmd-z", before), ("cmd-shift-z", after)] {
        visual.simulate_keystrokes(shortcut);
        pump_until(&editor, cx, settled);
        assert_eq!(
            editor.read_with(cx, |view, _| read(view, device)),
            expected,
            "{shortcut}"
        );
    }
}

fn open_recording_eq(
    cx: &mut TestAppContext,
    original: hex_lattice_contract::NativeDeviceState,
) -> (crate::editor::worker_ui_fixture::WorkerUiFixture, DeviceId) {
    let mut fixture = crate::editor::worker_ui_fixture::open_with_section_support(
        cx,
        vec![Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "eq recording".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Effect,
                state: original,
            },
        )],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.simulate_resize(size(px(1500.0), px(650.0)));
    visual.update(|window, _| window.activate_window());
    let device = editor.update(&mut visual, |view, cx| {
        let track = &view.state.as_ref().unwrap().project.tracks()[0];
        let device = track.devices()[0].id();
        view.selected_track = Some(track.id());
        view.device_panel.owner = Some(DevicePanelOwner::Track(track.id()));
        view.device_panel.active = true;
        view.audio_detail.clip_view_open = true;
        view.settings.playback.preferences.start_playback_on_record = false;
        view.toggle_automation_record();
        view.toggle_normal_record();
        cx.notify();
        device
    });
    drain_recording_eq(&editor, &mut visual, &mut fixture.backend, false);
    editor.update(&mut visual, |view, _| view.toggle_play());
    drain_recording_eq(&editor, &mut visual, &mut fixture.backend, true);
    (fixture, device)
}

fn drain_recording_eq(
    editor: &gpui::Entity<EditorView>,
    visual: &mut VisualTestContext,
    backend: &mut hex_audio::worker_fixture::HeadlessBackend,
    playing: bool,
) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        backend.render(&mut [[0.; 2]; 64]).unwrap();
        if editor.update(visual, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "{:?}", view.error);
            cx.notify();
            settled(view) && view.automation_record_active() == playing
        }) {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    visual.run_until_parked();
}

fn replay_recorded_eq(
    editor: &gpui::Entity<EditorView>,
    visual: &mut VisualTestContext,
    backend: &mut hex_audio::worker_fixture::HeadlessBackend,
) {
    let recorded = editor.update(visual, |v, _| {
        let project = v.state.as_ref().unwrap().project.clone();
        if v.automation_record_armed() {
            v.toggle_normal_record();
        }
        v.play_from(0);
        project
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        backend.render(&mut [[0.; 2]; 64]).unwrap();
        if editor.update(visual, |v, cx| {
            v.tick(cx);
            assert!(v.error.is_none(), "{:?}", v.error);
            v.audio_status()
                .is_some_and(|s| s.playing.load(std::sync::atomic::Ordering::Acquire))
        }) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "replay did not start");
        std::thread::yield_now();
    }
    for _ in 0..16 {
        backend.render(&mut [[0.; 2]; 64]).unwrap();
    }
    editor.update(visual, |v, _| v.toggle_play());
    drain_recording_eq(editor, visual, backend, false);
    editor.read_with(visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, recorded);
    });
}

#[gpui::test]
fn eq_solo_recording_keeps_the_latched_pair_across_solo(cx: &mut TestAppContext) {
    check_solo_during_eq_take(cx, false);
}

#[gpui::test]
fn eq_solo_recording_keeps_both_axes_when_stop_precedes_the_receipt(cx: &mut TestAppContext) {
    check_solo_during_eq_take(cx, true);
}

fn check_solo_during_eq_take(cx: &mut TestAppContext, immediate: bool) {
    use hex_devices::eq::{Node, NodeId, NodeParameter};
    use hex_lattice_contract::DeviceAutomationTarget;
    let id = NodeId::new(1).unwrap();
    let mut eq = EqState::default();
    eq.add(Node::new(id, 1000., 0., 0).unwrap()).unwrap();
    let original = eq.encode().unwrap();
    let (mut fixture, device) = open_recording_eq(cx, original.clone());
    let editor = fixture.editor.clone();
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.run_until_parked();
    editor.update(&mut visual, |v, _| {
        v.recording.console_automation.latch_for_test()
    });
    let [x, y] = editor.read_with(&visual, |v, cx| {
        eq_panel::graph_for_test(v, device)
            .read(cx)
            .node_position(id.value())
            .unwrap()
    });
    let start = plot(&mut visual, device, x, y);
    let mid = plot(&mut visual, device, x + 0.06, y + 0.08);
    let end = plot(&mut visual, device, x + 0.12, y + 0.15);
    let mods = Modifiers::default();
    visual.simulate_mouse_down(start, MouseButton::Left, mods);
    visual.simulate_mouse_move(mid, Some(MouseButton::Left), mods);
    for _ in 0..8 {
        fixture.backend.render(&mut [[0.; 2]; 64]).unwrap();
        editor.update(&mut visual, |v, cx| v.tick(cx));
    }
    visual.simulate_mouse_move(end, Some(MouseButton::Left), mods);
    visual.simulate_mouse_up(end, MouseButton::Left, mods);
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.recording.console_automation.has_latched())
    });
    visual.simulate_keystrokes("s");
    if immediate {
        // Both toggles race Stop along with the first Solo.
        editor.update(&mut visual, |v, _| {
            v.clear_all_solos();
            v.isolate_selected_tracks_solo();
        });
    } else {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            fixture.backend.render(&mut [[0.; 2]; 64]).unwrap();
            if editor.update(&mut visual, |v, cx| {
                v.tick(cx);
                assert!(v.error.is_none(), "{:?}", v.error);
                v.state.as_ref().unwrap().project.tracks()[0].soloed()
            }) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Solo must work while latched"
            );
            std::thread::yield_now();
        }
    }
    editor.update(&mut visual, |v, _| v.toggle_play());
    drain_recording_eq(&editor, &mut visual, &mut fixture.backend, false);
    replay_recorded_eq(&editor, &mut visual, &mut fixture.backend);
    editor.update(&mut visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        assert!(project.tracks()[0].soloed());
        let eq = project.device(device).unwrap();
        assert_eq!(eq.automation().len(), 2);
        assert_eq!(eq.state(), &original);
        for field in [NodeParameter::Frequency, NodeParameter::Gain] {
            let axis = DeviceAutomationTarget::Parameter(id.parameter(field).unwrap());
            let lane = eq.automation_target(axis).expect("recorded EQ axis");
            assert!(lane.points.len() >= 2 && lane.touch.is_empty());
            assert!(
                lane.points.windows(2).any(|p| p[0].value != p[1].value),
                "{field:?}"
            );
        }
        assert!(v.enqueue(Request::Undo));
    });
    drain_recording_eq(&editor, &mut visual, &mut fixture.backend, false);
    editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        assert!(project.tracks()[0].soloed());
        assert!(project.device(device).unwrap().automation().is_empty());
    });
    fixture.finish(cx);
}

#[gpui::test]
fn creating_an_eq_node_records_both_axes_before_the_first_preview_receipt(cx: &mut TestAppContext) {
    check_creation_recording(cx, false);
}

#[gpui::test]
fn stopping_at_eq_creation_release_preserves_the_unacknowledged_drag(cx: &mut TestAppContext) {
    check_creation_recording(cx, true);
}

fn check_creation_recording(cx: &mut TestAppContext, immediate_stop: bool) {
    use hex_devices::eq::NodeParameter;
    use hex_lattice_contract::DeviceAutomationTarget;
    let original = EqState::default().encode().unwrap();
    let (mut fixture, device) = open_recording_eq(cx, original.clone());
    let editor = fixture.editor.clone();
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.run_until_parked();
    let start = plot(&mut visual, device, 0.42, 0.45);
    let mid = plot(&mut visual, device, 0.67, 0.75);
    let end = plot(&mut visual, device, 0.52, 0.33);
    let mods = Modifiers::default();
    let frame = |visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| v.current_pass_clock().unwrap().content_frame)
    };
    let first = frame(&visual);
    eq_double_click_down(&mut visual, start);
    // Advance the actual applied clock without servicing the gesture reply.
    for _ in 0..8 {
        fixture.backend.render(&mut [[0.; 2]; 64]).unwrap();
    }
    let turn = frame(&visual);
    visual.simulate_mouse_move(mid, Some(MouseButton::Left), mods);
    for _ in 0..8 {
        fixture.backend.render(&mut [[0.; 2]; 64]).unwrap();
    }
    let release = frame(&visual);
    visual.simulate_mouse_move(end, Some(MouseButton::Left), mods);
    visual.simulate_mouse_up(end, MouseButton::Left, mods);
    if !immediate_stop {
        drain_recording_eq(&editor, &mut visual, &mut fixture.backend, true);
    }
    editor.update(&mut visual, |v, _| v.toggle_play());
    drain_recording_eq(&editor, &mut visual, &mut fixture.backend, false);
    let id = editor.read_with(&visual, |v, _| {
        let eq = v.state.as_ref().unwrap().project.device(device).unwrap();
        let state = EqState::from_editor(eq.state()).unwrap();
        assert_eq!(state.nodes.len(), 1);
        let id = state.nodes[0].id;
        assert_eq!(
            eq.automation().len(),
            2,
            "a single creation drag must record frequency and gain"
        );
        for field in [NodeParameter::Frequency, NodeParameter::Gain] {
            let axis = DeviceAutomationTarget::Parameter(id.parameter(field).unwrap());
            let lane = eq.automation_target(axis).expect("recorded new EQ axis");
            let project = &v.state.as_ref().unwrap().project;
            for (at, x, y) in [
                (first, 0.42, 0.45),
                (turn, 0.67, 0.75),
                (release, 0.52, 0.33),
            ] {
                let value = if field == NodeParameter::Frequency {
                    hex_ui_model::eq_panel::group_move::frequency_from_x(x, project.sample_rate())
                } else {
                    y * 48. - 24.
                };
                let expected = field
                    .normalized(hex_lattice_contract::ParameterValue::Float(value))
                    .unwrap();
                // Permit sub-pixel rounding of the simulated pointer.
                assert!(
                    lane.points.iter().any(|point| project
                        .tempo_map()
                        .beat_to_frame(point.beat)
                        .unwrap()
                        == at
                        && (point.value.get() - expected).abs() < 0.001),
                    "{field:?} did not reach {expected} at frame {at}: {:?}",
                    lane.points
                );
            }
        }
        id
    });
    for field in [NodeParameter::Frequency, NodeParameter::Gain] {
        let parameter = id.parameter(field).unwrap().value();
        assert!(
            [true, false].into_iter().any(|main| {
                let selector = Box::leak(
                    format!("automation-plot-{}-{parameter}-{main}", device.value())
                        .into_boxed_str(),
                );
                visual.debug_bounds(selector).is_some()
            }),
            "the new {field:?} lane should be visible after release"
        );
    }
    replay_recorded_eq(&editor, &mut visual, &mut fixture.backend);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    drain_recording_eq(&editor, &mut visual, &mut fixture.backend, false);
    editor.read_with(&visual, |v, _| {
        let eq = v.state.as_ref().unwrap().project.device(device).unwrap();
        assert_eq!(eq.state(), &original);
        assert!(eq.automation().is_empty());
    });
}

#[gpui::test]
fn eq_node_drag_records_changed_axes_as_one_undoable_pass(cx: &mut TestAppContext) {
    use hex_devices::eq::{Node, NodeId, NodeParameter};
    use hex_lattice_contract::DeviceAutomationTarget;
    let id = NodeId::new(1).unwrap();
    let mut eq = EqState::default();
    eq.add(Node::new(id, 1000., 0., 0).unwrap()).unwrap();
    let original = eq.encode().unwrap();
    let (mut fixture, device) = open_recording_eq(cx, original.clone());
    let editor = fixture.editor.clone();
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.run_until_parked();
    for (modifiers, fields) in [
        (
            Modifiers::default(),
            &[NodeParameter::Frequency, NodeParameter::Gain][..],
        ),
        (Modifiers::command(), &[NodeParameter::Q][..]),
    ] {
        let [x, y] = editor.read_with(&visual, |view, cx| {
            eq_panel::graph_for_test(view, device)
                .read(cx)
                .node_position(id.value())
                .unwrap()
        });
        let start = plot(&mut visual, device, x, y);
        let middle = plot(&mut visual, device, x + 0.06, y + 0.08);
        let end = plot(&mut visual, device, x + 0.12, y + 0.15);
        visual.simulate_mouse_down(start, MouseButton::Left, modifiers);
        visual.simulate_mouse_move(middle, Some(MouseButton::Left), modifiers);
        let check_live = |view: &EditorView, growing: bool| {
            let state = view.state.as_ref().unwrap();
            let eq = state.project.device(device).unwrap();
            let owner = DevicePanelOwner::Track(state.project.tracks()[0].id());
            assert!(eq.automation().is_empty());
            for &field in fields {
                let kind = DeviceAutomationTarget::Parameter(id.parameter(field).unwrap());
                assert!(
                    view.has_recorded_parameter_preview(eq, kind),
                    "missing live accent for {kind:?}"
                );
                let entry = crate::editor::device_automation::Entry::read(
                    &state.project,
                    view.project_generation,
                    owner,
                    device,
                    kind,
                )
                .unwrap();
                let mut segments = 0;
                assert!(
                    view.visit_native_automation_preview(
                        &entry,
                        state.revision,
                        &state.project,
                        |_, _| segments += 1
                    )
                    .is_some()
                );
                if growing {
                    assert!(segments > 0, "missing trace for {kind:?}");
                }
            }
        };
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| check_live(view, false));
        for &field in fields {
            let parameter = id.parameter(field).unwrap().value();
            assert!(
                [true, false].into_iter().any(|main| {
                    let selector = Box::leak(
                        format!("automation-plot-{}-{parameter}-{main}", device.value())
                            .into_boxed_str(),
                    );
                    visual.debug_bounds(selector).is_some()
                }),
                "missing plot for {field:?}"
            );
        }
        for _ in 0..8 {
            fixture.backend.render(&mut [[0.; 2]; 64]).unwrap();
            editor.update(&mut visual, |view, cx| view.tick(cx));
        }
        visual.simulate_mouse_move(end, Some(MouseButton::Left), modifiers);
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| check_live(view, true));
        visual.simulate_mouse_up(end, MouseButton::Left, modifiers);
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| check_live(view, true));
        drain_recording_eq(&editor, &mut visual, &mut fixture.backend, true);
        editor.update(&mut visual, |view, _| {
            let eq = view.state.as_ref().unwrap().project.device(device).unwrap();
            assert!(view.recording.console_automation.pending_graph.is_none());
            assert_eq!(eq.automation().len(), fields.len());
            for &field in fields {
                let target = DeviceAutomationTarget::Parameter(id.parameter(field).unwrap());
                let lane = eq.automation_target(target).expect("recorded eq axis");
                assert!(lane.points.len() >= 2 && lane.touch.is_empty());
            }
            assert_eq!(eq.state(), &original);
            assert!(view.enqueue(Request::Undo));
        });
        drain_recording_eq(&editor, &mut visual, &mut fixture.backend, true);
        editor.read_with(&visual, |view, _| {
            let eq = view.state.as_ref().unwrap().project.device(device).unwrap();
            assert!(eq.automation().is_empty());
        });
    }
    fixture.finish(cx);
}

#[gpui::test]
fn eq_node_labels_focus_the_value_and_select_automation_without_an_edit(cx: &mut TestAppContext) {
    use hex_devices::eq::NodeParameter;
    use hex_lattice_contract::DeviceAutomationTarget;

    let (handle, editor, _root, device) = node_window(cx, 0.5);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let (node, revision) = editor.read_with(cx, |view, _| {
        (
            read(view, device).nodes[0],
            view.state.as_ref().unwrap().revision,
        )
    });
    let mut previous = None;
    for field in [
        NodeParameter::Q,
        NodeParameter::Frequency,
        NodeParameter::Gain,
    ] {
        let id = node.id.parameter(field).unwrap();
        let row = visual
            .debug_bounds(Box::leak(
                format!("eq-control-{}-{}", device.value(), id.value()).into_boxed_str(),
            ))
            .unwrap();
        visual.simulate_click(
            point(row.left() + px(4.), row.center().y),
            Modifiers::default(),
        );
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let target = view
                .tracks
                .automation_view
                .devices
                .main_target_for_test()
                .expect("label selects an automation lane");
            assert_eq!(target.device, device);
            assert_eq!(target.kind, DeviceAutomationTarget::Parameter(id));
            assert_eq!(view.state.as_ref().unwrap().revision, revision);
            assert_eq!(read(view, device).nodes[0], node);
            assert!(view.device_panel.gesture.snapshot().is_none());
        });
        let corner: &'static str = Box::leak(
            format!(
                "device-{}-parameter-{}-focus-top-left-horizontal",
                device.value(),
                id.value()
            )
            .into_boxed_str(),
        );
        assert!(visual.debug_bounds(corner).is_some(), "missing {corner}");
        if let Some(old) = previous.replace(corner) {
            assert!(visual.debug_bounds(old).is_none());
        } else {
            editor.update(&mut visual, |view, cx| {
                assert!(!view.tracks.automation_view.enabled);
                view.set_mode(crate::editor::EditorMode::Arrangement);
                assert!(view.toggle_automation_view(cx));
            });
            visual.run_until_parked();
        }
    }
}
