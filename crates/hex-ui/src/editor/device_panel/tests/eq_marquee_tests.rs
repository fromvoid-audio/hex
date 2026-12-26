//! Blank-space gestures and group move/delete through the real EQ graph and worker.
use super::*;

const SHIFT: Modifiers = Modifiers {
    control: false,
    alt: false,
    shift: true,
    platform: false,
    function: false,
};
const SHIFT_CMD: Modifiers = Modifiers {
    platform: true,
    ..SHIFT
};
const NODE_X: [f32; 3] = [0.3, 0.45, 0.8];

/// Three bell nodes created by double-clicks at known graph positions.
fn three_nodes(
    cx: &mut TestAppContext,
) -> (
    gpui::AnyWindowHandle,
    gpui::Entity<EditorView>,
    graph_layout_tests::BrowserRoot,
    DeviceId,
    EqState,
) {
    let (service, state, track, device) = fixture();
    let (handle, editor, root) = graph_layout_tests::bounded_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.simulate_resize(size(px(1500.0), px(650.0)));
    visual.run_until_parked();
    for (count, x) in NODE_X.into_iter().enumerate() {
        let at = plot(&mut visual, device, x, 0.5);
        eq_double_click(&mut visual, at);
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device).nodes.len() == count + 1
        });
    }
    let before = editor.read_with(cx, |view, _| read(view, device));
    (handle, editor, root, device, before)
}

fn marquee(
    visual: &mut VisualTestContext,
    device: DeviceId,
    from: [f32; 2],
    to: [f32; 2],
    modifiers: Modifiers,
) {
    let from = plot(visual, device, from[0], from[1]);
    let to = plot(visual, device, to[0], to[1]);
    visual.simulate_mouse_down(from, MouseButton::Left, modifiers);
    visual.simulate_mouse_move(to, Some(MouseButton::Left), modifiers);
    visual.simulate_mouse_up(to, MouseButton::Left, modifiers);
    visual.run_until_parked();
}

fn group(editor: &gpui::Entity<EditorView>, cx: &mut TestAppContext, device: DeviceId) -> Vec<u32> {
    editor.read_with(cx, |view, _| {
        let mut ids: Vec<_> = eq_panel::selection_for_test(view, device)
            .1
            .iter()
            .map(|id| id.value())
            .collect();
        ids.sort_unstable();
        ids
    })
}

#[gpui::test]
fn eq_channel_switch_moves_the_highlight_and_retires_hidden_band_actions(cx: &mut TestAppContext) {
    let (handle, editor, _root, device, before) = three_nodes(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    marquee(
        &mut visual,
        device,
        [0.25, 0.7],
        [0.5, 0.3],
        Modifiers::default(),
    );
    assert_eq!(group(&editor, cx, device).len(), 2);
    let stereo = Box::leak(format!("eq-bank-{}-0", device.value()).into_boxed_str());
    let left = Box::leak(format!("eq-bank-{}-1", device.value()).into_boxed_str());
    let active = visual.rendered_background(stereo).unwrap();
    let idle = visual.rendered_background(left).unwrap();
    assert_ne!(active, idle, "the current channel must be visible");
    let remove = visual.debug_bounds(selector("eq-remove", device)).unwrap();
    assert_action_label_fits(&mut visual, "remove 2", remove);
    let target = visual.debug_bounds(left).unwrap().center();
    visual.simulate_click(target, Modifiers::default());
    visual.simulate_mouse_move(remove.center(), None, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(visual.rendered_background(left), Some(active));
    assert_eq!(visual.rendered_background(stereo), Some(idle));
    assert!(visual.debug_bounds(selector("eq-remove", device)).is_none());
    assert!(visual.debug_bounds(selector("eq-hint", device)).is_some());
    editor.read_with(cx, |view, _| {
        assert_eq!(eq_panel::selection_for_test(view, device), (None, vec![]));
        assert_eq!(read(view, device), before);
    });
}

#[gpui::test]
fn eq_blank_drag_selects_nodes_shift_cmd_toggles_and_group_delete_undoes_in_one_step(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device, before) = three_nodes(cx);
    let ids: Vec<u32> = before.nodes.iter().map(|node| node.id.value()).collect();
    let mut visual = VisualTestContext::from_window(handle, cx);
    let plain = Modifiers::default();
    marquee(&mut visual, device, [0.5, 0.7], [0.25, 0.3], plain);
    assert_eq!(group(&editor, cx, device), ids[..2]);
    editor.read_with(cx, |view, _| {
        assert_eq!(read(view, device), before, "selection authors nothing");
        assert!(settled(view));
    });
    marquee(&mut visual, device, [0.75, 0.7], [0.85, 0.3], SHIFT_CMD);
    assert_eq!(group(&editor, cx, device), ids);
    let blank = plot(&mut visual, device, 0.6, 0.7);
    visual.simulate_click(blank, plain);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(eq_panel::selection_for_test(view, device), (None, vec![]));
        assert_eq!(read(view, device), before, "a blank click authors nothing");
        assert!(settled(view));
    });
    marquee(&mut visual, device, [0.75, 0.7], [0.85, 0.3], plain);
    editor.read_with(cx, |view, _| {
        assert_eq!(
            eq_panel::selection_for_test(view, device),
            (Some(before.nodes[2].id), vec![])
        );
    });
    marquee(&mut visual, device, [0.25, 0.7], [0.5, 0.3], plain);
    visual.simulate_keystrokes("backspace");
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes.len() == 1
    });
    editor.read_with(cx, |view, _| {
        assert_eq!(read(view, device).nodes[0].id.value(), ids[2]);
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
}

#[gpui::test]
fn eq_group_drag_moves_every_selected_node_and_undoes_in_one_step(cx: &mut TestAppContext) {
    let (handle, editor, _root, device, before) = three_nodes(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    marquee(
        &mut visual,
        device,
        [0.25, 0.7],
        [0.5, 0.3],
        Modifiers::default(),
    );
    assert_eq!(group(&editor, cx, device).len(), 2);
    let start = plot(&mut visual, device, NODE_X[0], 0.5);
    let end = plot(&mut visual, device, NODE_X[0] + 0.05, 0.65);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) != before
    });
    let after = editor.read_with(cx, |view, _| read(view, device));
    let gain = |state: &EqState, index: usize| state.nodes[index].gain_db;
    let frequency = |state: &EqState, index: usize| state.nodes[index].frequency_hz;
    let raised = gain(&after, 0) - gain(&before, 0);
    assert!(raised > 5.0, "first node gain rose by {raised} dB");
    assert!(
        (gain(&after, 1) - gain(&before, 1) - raised).abs() < 0.05,
        "grouped nodes share the same gain delta"
    );
    // Equal horizontal travel on a log axis keeps the frequency ratio.
    let ratio = frequency(&after, 0) / frequency(&before, 0);
    assert!(ratio > 1.0);
    assert!((frequency(&after, 1) / frequency(&before, 1) - ratio).abs() < 0.01);
    assert_eq!(after.nodes[2], before.nodes[2], "unselected node stays put");
    assert_eq!(
        group(&editor, cx, device).len(),
        2,
        "a drag keeps the group"
    );
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
}

#[gpui::test]
fn eq_double_click_drag_creates_one_node_at_release_and_undoes_in_one_step(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device, before) = three_nodes(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let start = plot(&mut visual, device, 0.6, 0.8);
    let end = plot(&mut visual, device, 0.7, 0.625);
    eq_double_click_down(&mut visual, start);
    visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(read(view, device), before, "creation is still held");
        assert!(view.device_panel.gesture.snapshot().is_some());
    });
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes.len() == before.nodes.len() + 1
    });
    editor.read_with(cx, |view, _| {
        let after = read(view, device);
        assert_eq!(&after.nodes[..before.nodes.len()], &before.nodes);
        let created = after.nodes.last().unwrap();
        assert!((created.frequency_hz - 20.0 * 1000.0_f32.powf(0.7)).abs() < 0.1);
        assert!((created.gain_db - 6.0).abs() < 0.01);
        assert_eq!(
            eq_panel::selection_for_test(view, device),
            (Some(created.id), vec![])
        );
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
}

#[gpui::test]
fn eq_curve_hover_preview_and_plain_grab_creates_node_without_command(cx: &mut TestAppContext) {
    let (handle, editor, _root, device, before) = three_nodes(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let plain = Modifiers::default();
    let preview_selector =
        Box::leak(format!("eq-response-{}-curve-preview", device.value()).into_boxed_str());

    // Hovering blank space away from the flat 0 dB curve shows no curve preview,
    // and dragging without Command runs marquee selection instead of creating.
    let away = plot(&mut visual, device, 0.65, 0.85);
    visual.simulate_mouse_move(away, None, plain);
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(preview_selector).is_none(),
        "blank space away from the curve must not show a curve preview"
    );
    marquee(&mut visual, device, [0.5, 0.7], [0.25, 0.3], plain);
    assert_eq!(group(&editor, cx, device).len(), 2);
    editor.read_with(cx, |view, _| assert_eq!(read(view, device), before));

    // Dragging on the curve WITHOUT hovering it first (no visible preview) must not create.
    let on_curve = plot(&mut visual, device, 0.65, 0.5);
    let end = plot(&mut visual, device, 0.65, 0.625);
    let outside = plot(&mut visual, device, 0.65, 0.85);
    visual.simulate_mouse_move(outside, None, plain);
    visual.run_until_parked();
    assert!(visual.debug_bounds(preview_selector).is_none());
    visual.simulate_mouse_down(on_curve, MouseButton::Left, plain);
    visual.simulate_mouse_move(end, Some(MouseButton::Left), plain);
    visual.simulate_mouse_up(end, MouseButton::Left, plain);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(
            read(view, device),
            before,
            "plain drag on the curve requires an active hovered preview"
        );
    });

    // Hovering near the curve shows the little node preview on the curve.
    let near_curve = plot(&mut visual, device, 0.65, 0.52);
    visual.simulate_mouse_move(near_curve, None, plain);
    visual.run_until_parked();
    let preview = visual
        .debug_bounds(preview_selector)
        .expect("hovering the EQ curve shows a preview dot on the curve");
    assert!((f32::from(preview.center().y - on_curve.y)).abs() < 1.0);

    // A stationary plain click on the curve does not add a point.
    visual.simulate_click(near_curve, plain);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(read(view, device), before);
        assert_eq!(eq_panel::selection_for_test(view, device), (None, vec![]));
    });

    // Grabbing the visible curve preview with a plain drag (no Command) adds
    // and positions one Bell node in one undoable step.
    assert!(
        visual.debug_bounds(preview_selector).is_some(),
        "preview remains visible under the stationary cursor on the curve"
    );
    visual.simulate_mouse_down(near_curve, MouseButton::Left, plain);
    visual.simulate_mouse_move(end, Some(MouseButton::Left), plain);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(
            read(view, device),
            before,
            "creation stays held until release"
        );
        assert!(view.device_panel.gesture.snapshot().is_some());
    });
    visual.simulate_mouse_up(end, MouseButton::Left, plain);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes.len() == before.nodes.len() + 1
    });
    editor.read_with(cx, |view, _| {
        let after = read(view, device);
        let created = after.nodes.last().unwrap();
        assert_eq!(created.kind, hex_devices::eq::NodeKind::Bell);
        assert!((created.frequency_hz - 20.0 * 1000.0_f32.powf(0.65)).abs() < 0.5);
        // Dragged from y=0.52 to y=0.625 (+0.105 normalized delta from curve y=0.50 -> ~+5.04 dB).
        assert!(created.gain_db > 4.0 && created.gain_db < 6.5);
        assert_eq!(
            eq_panel::selection_for_test(view, device),
            (Some(created.id), vec![])
        );
    });
    // Hovering the lifted shoulder of the newly boosted curve previews above 0 dB.
    let shoulder = plot(&mut visual, device, 0.60, 0.57);
    visual.simulate_mouse_move(shoulder, None, plain);
    visual.run_until_parked();
    let lifted_preview = visual
        .debug_bounds(preview_selector)
        .expect("hovering the lifted response curve shows the preview on the shaped curve");
    assert!(
        lifted_preview.center().y < on_curve.y - px(2.0),
        "shaped-curve preview sits above the flat 0 dB line: preview={lifted_preview:?}, zero_db_y={:?}",
        on_curve.y
    );

    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });

    // Grabbing the curve on the far left/right edges ALWAYS creates shelves (never cuts),
    // while double-clicking the left/right side zones creates cuts.
    for (x, expected_shelf, shelf_hint) in [
        (0.02, hex_devices::eq::NodeKind::LowShelf, "low-shelf"),
        (0.98, hex_devices::eq::NodeKind::HighShelf, "high-shelf"),
    ] {
        let edge_curve = plot(&mut visual, device, x, 0.5);
        let dragged = plot(&mut visual, device, x, 0.625);
        let hint_sel = Box::leak(
            format!("eq-response-{}-creation-hint-{shelf_hint}", device.value()).into_boxed_str(),
        );
        visual.simulate_mouse_move(edge_curve, None, plain);
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(preview_selector).is_some(),
            "hovering side curve at x={x} shows curve preview"
        );
        assert!(
            visual.debug_bounds(hint_sel).is_some(),
            "hovering side curve at x={x} shows {shelf_hint} hint"
        );
        visual.simulate_mouse_down(edge_curve, MouseButton::Left, plain);
        visual.simulate_mouse_move(dragged, Some(MouseButton::Left), plain);
        visual.simulate_mouse_up(dragged, MouseButton::Left, plain);
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device).nodes.len() == before.nodes.len() + 1
        });
        editor.read_with(cx, |view, _| {
            let after = read(view, device);
            assert_eq!(
                after.nodes.last().unwrap().kind,
                expected_shelf,
                "grabbing side curve at x={x} must create {expected_shelf:?}"
            );
        });
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device) == before
        });
    }

    for (x, y, expected_cut) in [
        (0.10, 0.35, hex_devices::eq::NodeKind::LowCut),
        (0.10, 0.50, hex_devices::eq::NodeKind::LowCut),
        (0.90, 0.35, hex_devices::eq::NodeKind::HighCut),
    ] {
        let at = plot(&mut visual, device, x, y);
        visual.simulate_mouse_move(at, None, plain);
        visual.run_until_parked();
        eq_double_click(&mut visual, at);
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device).nodes.len() == before.nodes.len() + 1
        });
        editor.read_with(cx, |view, _| {
            let after = read(view, device);
            assert_eq!(
                after.nodes.last().unwrap().kind,
                expected_cut,
                "double-clicking side at ({x}, {y}) must create {expected_cut:?}"
            );
        });
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, |view| {
            settled(view) && read(view, device) == before
        });
    }
}

#[gpui::test]
fn eq_group_drag_and_node_scroll_survive_mismatched_and_nested_events(cx: &mut TestAppContext) {
    let (handle, editor, _root, device, before) = three_nodes(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let plain = Modifiers::default();

    // 1. Marquee select 2 nodes and start an EQ group drag.
    marquee(&mut visual, device, [0.5, 0.7], [0.25, 0.3], plain);
    let selected_group = editor.read_with(&visual, |view, _| {
        eq_panel::selection_for_test(view, device).1
    });
    assert_eq!(selected_group.len(), 2);
    let first_node = before
        .nodes
        .iter()
        .find(|n| n.id == selected_group[0])
        .copied()
        .unwrap();
    let other_node = before
        .nodes
        .iter()
        .find(|n| n.id != selected_group[0])
        .copied()
        .unwrap();

    editor.update(&mut visual, |view, cx| {
        let begin = hex_widgets::ResponseGraphEvent {
            phase: hex_widgets::ResponseGraphPhase::Begin,
            node_id: first_node.id.value(),
            position: [0.35, 0.5],
            modifiers: plain,
        };
        eq_panel::gestures::group_event(view, cx, device, first_node, &selected_group, begin);
        assert!(
            view.device_panel
                .eq_panels
                .get(&device)
                .is_some_and(|p| p.group_drag.is_some())
        );

        // Mismatched node event must NOT drop the active group drag.
        let mismatched = hex_widgets::ResponseGraphEvent {
            phase: hex_widgets::ResponseGraphPhase::Change,
            node_id: other_node.id.value(),
            position: [0.5, 0.5],
            modifiers: plain,
        };
        eq_panel::gestures::group_event(view, cx, device, other_node, &selected_group, mismatched);
        assert!(
            view.device_panel
                .eq_panels
                .get(&device)
                .is_some_and(|p| p.group_drag.is_some()),
            "mismatched node event must not drop active EQ group drag"
        );

        // Real Commit on grabbed node must still finish cleanly.
        let commit = hex_widgets::ResponseGraphEvent {
            phase: hex_widgets::ResponseGraphPhase::Commit,
            node_id: first_node.id.value(),
            position: [0.45, 0.6],
            modifiers: plain,
        };
        eq_panel::gestures::group_event(view, cx, device, first_node, &selected_group, commit);
    });
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) != before
    });
    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.gesture.snapshot().is_none());
        assert!(
            view.device_panel
                .eq_panels
                .get(&device)
                .is_some_and(|p| p.group_drag.is_none())
        );
    });

    // 2. Create a LowCut node at the left edge and verify nested Begin does not wipe active node_scroll.
    let low_cut_pt = plot(&mut visual, device, 0.04, 0.5);
    eq_double_click(&mut visual, low_cut_pt);
    pump_until(&editor, cx, |view| {
        settled(view)
            && read(view, device)
                .nodes
                .iter()
                .any(|n| n.kind == hex_devices::eq::NodeKind::LowCut)
    });
    let cut = editor.read_with(&visual, |view, _| {
        read(view, device)
            .nodes
            .into_iter()
            .find(|n| n.kind == hex_devices::eq::NodeKind::LowCut)
            .expect("low cut node")
    });
    editor.update(&mut visual, |view, _| {
        let generation = view.project_generation;
        let begin = hex_widgets::ResponseGraphScrollEvent {
            phase: hex_widgets::ResponseGraphScrollPhase::Begin,
            gesture_id: 1,
            node_id: cut.id.value(),
            shift: true,
            steps: 0,
        };
        eq_panel::gestures::scroll_event_core(view, device, generation, begin);
        assert!(
            view.device_panel
                .eq_panels
                .get(&device)
                .is_some_and(|p| p.node_scroll.is_some())
        );
        let nested = hex_widgets::ResponseGraphScrollEvent {
            phase: hex_widgets::ResponseGraphScrollPhase::Begin,
            gesture_id: 2,
            node_id: cut.id.value(),
            shift: true,
            steps: 0,
        };
        eq_panel::gestures::scroll_event_core(view, device, generation, nested);
        assert!(
            view.device_panel
                .eq_panels
                .get(&device)
                .is_some_and(|p| p.node_scroll.is_some_and(|s| s.stream == 1)),
            "nested Begin must not wipe active node_scroll"
        );
        let commit = hex_widgets::ResponseGraphScrollEvent {
            phase: hex_widgets::ResponseGraphScrollPhase::Commit,
            gesture_id: 1,
            node_id: cut.id.value(),
            shift: true,
            steps: 1,
        };
        eq_panel::gestures::scroll_event_core(view, device, generation, commit);
    });
    pump_until(&editor, cx, settled);
    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.gesture.snapshot().is_none());
        assert!(
            view.device_panel
                .eq_panels
                .get(&device)
                .is_some_and(|p| p.node_scroll.is_none())
        );
    });
}

#[gpui::test]
fn eq_slash_toggles_selected_single_and_multi_nodes_uniformly_and_preserves_device_bypass(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _root, device, before) = three_nodes(cx);
    let ids: Vec<_> = before.nodes.iter().map(|node| node.id).collect();
    let mut visual = VisualTestContext::from_window(handle, cx);

    let enabled_flags = |editor: &gpui::Entity<EditorView>, cx: &mut TestAppContext| {
        editor.read_with(cx, |view, _| {
            let state = read(view, device);
            ids.iter()
                .map(|id| state.node(*id).unwrap().enabled)
                .collect::<Vec<_>>()
        })
    };
    let bypassed = |editor: &gpui::Entity<EditorView>, cx: &mut TestAppContext| {
        editor.read_with(cx, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .bypassed()
        })
    };

    // Single selected node: `/` disables only that node, keeps selection, and leaves device active.
    let first_pt = plot(&mut visual, device, NODE_X[0], 0.5);
    visual.simulate_click(first_pt, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("/");
    pump_until(&editor, cx, |view| {
        settled(view) && !read(view, device).node(ids[0]).unwrap().enabled
    });
    assert_eq!(enabled_flags(&editor, cx), vec![false, true, true]);
    assert!(!bypassed(&editor, cx));
    editor.read_with(cx, |view, _| {
        assert_eq!(
            eq_panel::selection_for_test(view, device),
            (Some(ids[0]), vec![])
        );
    });

    // Mixed multi-selection ([disabled, enabled]): `/` disables all selected uniformly.
    marquee(
        &mut visual,
        device,
        [0.25, 0.7],
        [0.5, 0.3],
        Modifiers::default(),
    );
    assert_eq!(group(&editor, cx, device).len(), 2);
    visual.simulate_keystrokes("/");
    pump_until(&editor, cx, |view| {
        settled(view) && !read(view, device).node(ids[1]).unwrap().enabled
    });
    assert_eq!(enabled_flags(&editor, cx), vec![false, false, true]);
    assert!(!bypassed(&editor, cx));

    // All selected disabled: `/` re-enables all selected uniformly in one atomic edit.
    visual.simulate_keystrokes("/");
    pump_until(&editor, cx, |view| {
        settled(view)
            && read(view, device).node(ids[0]).unwrap().enabled
            && read(view, device).node(ids[1]).unwrap().enabled
    });
    assert_eq!(enabled_flags(&editor, cx), vec![true, true, true]);
    assert!(!bypassed(&editor, cx));

    // One Undo reverts both re-enabled nodes together.
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view)
            && !read(view, device).node(ids[0]).unwrap().enabled
            && !read(view, device).node(ids[1]).unwrap().enabled
    });
    assert_eq!(enabled_flags(&editor, cx), vec![false, false, true]);

    // Focusing the EQ device card header keeps `/` toggling device bypass.
    let header = visual
        .debug_bounds(Box::leak(
            format!("device-drag-title-{}", device.value()).into_boxed_str(),
        ))
        .expect("eq card header bounds")
        .center();
    visual.simulate_click(header, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("/");
    pump_until(&editor, cx, |view| {
        settled(view)
            && view
                .state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .bypassed()
    });
    assert!(bypassed(&editor, cx));
    assert_eq!(enabled_flags(&editor, cx), vec![false, false, true]);
}

#[gpui::test]
fn eq_slash_toggles_selected_node_in_sibling_device_overlays_view(cx: &mut TestAppContext) {
    let directory = super::device_comparison_tests::Directory::new();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    receive_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack { name: "eq".into() },
        )))
        .unwrap();
    let Created::Track(track) = receive_service_event(&service).created.unwrap() else {
        panic!("track");
    };
    let node_id = hex_devices::eq::NodeId::new(1).unwrap();
    let mut eq_state = EqState::default();
    eq_state
        .add(hex_devices::eq::Node::new(node_id, 1000.0, 0.0, 0).unwrap())
        .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: eq_state.encode().unwrap(),
            },
        )))
        .unwrap();
    let state = receive_service_event(&service).state;
    let device = state.project.track(track).unwrap().devices()[0].id();
    let (handle, editor) = directory.hosted_window(cx, service, state, track, None);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.simulate_resize(size(px(1600.0), px(800.0)));
    visual.run_until_parked();
    assert!(
        editor.read_with(&visual, |view, _| view.uses_sibling_playback_overlay()),
        "EditorWindowRoot must host EQ ResponseGraph in sibling DeviceOverlaysView"
    );

    let graph = editor.read_with(&visual, |view, _| eq_panel::graph_for_test(view, device));
    let plot_bounds = graph
        .read_with(&visual, |graph, _| graph.plot_bounds())
        .expect("mounted EQ plot bounds");
    let pos = graph
        .read_with(&visual, |graph, _| graph.node_position(node_id.value()))
        .expect("node position");
    let screen = gpui::point(
        plot_bounds.left() + plot_bounds.size.width * pos[0],
        plot_bounds.top() + plot_bounds.size.height * (1.0 - pos[1]),
    );
    visual.simulate_click(screen, Modifiers::default());
    visual.run_until_parked();

    visual.simulate_keystrokes("/");
    pump_until(&editor, cx, |view| {
        settled(view) && !read(view, device).node(node_id).unwrap().enabled
    });
    editor.read_with(cx, |view, _| {
        assert!(
            !view
                .state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .bypassed()
        );
    });

    visual.simulate_keystrokes("/");
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).node(node_id).unwrap().enabled
    });
    editor.read_with(cx, |view, _| {
        assert!(
            !view
                .state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .bypassed()
        );
    });
}
