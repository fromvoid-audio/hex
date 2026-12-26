use super::*;

#[gpui::test]
fn multiband_has_three_aligned_lanes_and_all_controls_inside_card(cx: &mut TestAppContext) {
    let (service, state, track, device) =
        actor_native_effect_fixture(hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_TYPE_ID);
    let (handle, _editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.), px(860.)));
    visual.run_until_parked();
    let id = device.value();
    let mut bounds = |name: String| {
        visual
            .debug_bounds(Box::leak(name.clone().into_boxed_str()))
            .unwrap_or_else(|| panic!("missing {name}"))
    };
    let body = bounds(format!("device-body-{id}"));
    let card = bounds(format!("effect-device-{id}"));
    assert_eq!(body.size.width, px(816.));
    assert_eq!(
        card.size.width,
        body.size.width
            + px(hex_widgets::DEVICE_FRAME_HEADER_WIDTH
                + 2. * hex_widgets::DEVICE_FRAME_BORDER_WIDTH
                + device_meter::WIDTH),
        "compact body, separate host header and meter",
    );
    let lanes = [2, 1, 0].map(|band| bounds(format!("multiband-lane-{id}-{band}")));
    for lane in lanes {
        assert_eq!(lane.left(), lanes[0].left());
        assert_eq!(lane.size, lanes[0].size);
        assert_eq!(lane.size, size(px(410.), px(60.)));
    }
    assert!(lanes[0].bottom() <= lanes[1].top() && lanes[1].bottom() <= lanes[2].top());
    for parameter in 1_usize..=36 {
        let control = bounds(format!("device-{id}-parameter-{parameter}"));
        assert!(
            body.contains(&control.origin)
                && control.right() <= body.right()
                && control.bottom() <= body.bottom(),
            "{parameter}: {control:?} outside {body:?}"
        );
        if parameter <= 3 {
            assert!(control.right() <= lanes[0].left());
        }
        if (7..=27).contains(&parameter) {
            let lane = lanes[2 - (parameter - 7) / 7];
            assert!(
                control.center().y >= lane.top() && control.center().y <= lane.bottom(),
                "{parameter}"
            );
        }
        if parameter >= 28 {
            let lane = lanes[2 - (parameter - 28) / 3];
            assert!(control.top() >= lane.top() && control.bottom() <= lane.bottom());
            assert!(control.right() <= lane.left() && control.size.width >= px(18.));
            if !(parameter - 28).is_multiple_of(3) {
                let prev = bounds(format!("device-{id}-parameter-{}", parameter - 1));
                assert!(prev.right() < control.left(), "overlap at {parameter}");
            }
        }
    }
}

#[gpui::test]
fn multiband_switches_show_mute_solo_and_bypass_and_undo_independently(cx: &mut TestAppContext) {
    use hex_devices::multiband_dynamics::{MULTIBAND_DYNAMICS_TYPE_ID, parameter::*};
    let (service, state, track, device) = actor_native_effect_fixture(MULTIBAND_DYNAMICS_TYPE_ID);
    let original = state.project.clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.), px(860.)));
    visual.run_until_parked();
    let id = device.value();
    let idle = |view: &EditorView| {
        view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && view.device_panel.gesture_barriers.is_empty()
    };
    let steps = [
        (
            HIGH_SOLO,
            true,
            [None, Some("other solo"), Some("other solo")],
        ),
        (MID_SOLO, true, [None, None, Some("other solo")]),
        (HIGH_MUTE, true, [Some("muted"), None, Some("other solo")]),
        (
            MID_ENABLED,
            false,
            [Some("muted"), Some("bypass"), Some("other solo")],
        ),
        (
            LOW_MUTE,
            true,
            [Some("muted"), Some("bypass"), Some("muted")],
        ),
        (MID_ENABLED, true, [Some("muted"), None, Some("muted")]),
    ];
    for (parameter, expected, labels) in steps {
        let control = visual
            .debug_bounds(Box::leak(
                format!("device-{id}-parameter-{}", parameter.value()).into_boxed_str(),
            ))
            .expect("band switch");
        visual.simulate_click(control.center(), Modifiers::default());
        visual.run_until_parked();
        pump_until(&editor, cx, idle);
        visual.run_until_parked();
        editor.read_with(cx, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            let state = project.device(device).unwrap().state();
            assert_eq!(
                hex_engine::native_device_parameter(state, parameter).unwrap(),
                ParameterValue::Bool(expected)
            );
        });
        for (row, label) in labels.into_iter().enumerate() {
            for status in ["muted", "other solo", "bypass"] {
                let selector = format!("multiband-state-{id}-{}-{status}", 2 - row);
                assert_eq!(
                    visual
                        .debug_bounds(Box::leak(selector.clone().into_boxed_str()))
                        .is_some(),
                    label == Some(status),
                    "{selector} after {parameter:?}",
                );
            }
        }
    }
    for _ in steps {
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        pump_until(&editor, cx, idle);
        visual.run_until_parked();
    }
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, original)
    });
}

#[gpui::test]
fn multiband_edges_and_zones_edit_only_their_own_band(cx: &mut TestAppContext) {
    use hex_devices::multiband_dynamics::{MULTIBAND_DYNAMICS_TYPE_ID, parameter::*};
    let (service, state, track, device) = actor_native_effect_fixture(MULTIBAND_DYNAMICS_TYPE_ID);
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.), px(860.)));
    visual.run_until_parked();
    let lane = visual
        .debug_bounds(Box::leak(
            format!("multiband-lane-{}-2", device.value()).into_boxed_str(),
        ))
        .expect("high band");
    let value = |view: &EditorView, parameter| {
        hex_engine::native_device_parameter(
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .unwrap()
                .state(),
            parameter,
        )
        .unwrap()
    };
    for (x, dx, dy, parameter, expected) in [
        (0.5, 0.1, 0., HIGH_BELOW_THRESH, -32.),
        (0.15, 0., -50., HIGH_BELOW_RATIO, 1.),
        // Bring the edges together, then grab just left of the joined line.
        (0.6, 0.25, 0., HIGH_BELOW_THRESH, -12.),
        (0.845, -0.1, 0., HIGH_BELOW_THRESH, -20.),
    ] {
        let start = point(lane.left() + lane.size.width * x, lane.bottom() - px(12.));
        let end = point(start.x + lane.size.width * dx, start.y + px(dy));
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        let edited = editor.read_with(cx, |view, cx| {
            let ParameterControl::Float { entity, .. } =
                &view.device_panel.controls[&ParameterKey { device, parameter }]
            else {
                panic!("numeric binding")
            };
            entity.read(cx).value()
        });
        if parameter == HIGH_BELOW_THRESH {
            assert!((edited - expected).abs() < 0.1, "{edited} vs {expected}");
        } else {
            assert!(edited > 1., "{edited}");
        }
        pump_until(&editor, cx, |view| match value(view, parameter) {
            ParameterValue::Float(v) if parameter == HIGH_BELOW_THRESH => {
                (f64::from(v) - expected).abs() < 0.1
            }
            ParameterValue::Float(v) => v > 1.,
            _ => false,
        });
        visual.run_until_parked();
    }
    editor.read_with(cx, |view, _| {
        assert_eq!(value(view, LOW_BELOW_THRESH), ParameterValue::Float(-40.));
        assert_eq!(value(view, HIGH_ABOVE_THRESH), ParameterValue::Float(-12.));
        assert_eq!(value(view, HIGH_ABOVE_RATIO), ParameterValue::Float(1.));
    });
}

#[gpui::test]
fn multiband_inline_entry_survives_the_overlay_and_undo_restores_the_band(cx: &mut TestAppContext) {
    use hex_devices::multiband_dynamics::{
        MULTIBAND_DYNAMICS_TYPE_ID, parameter::MID_ABOVE_THRESH,
    };
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device) = actor_native_effect_fixture(MULTIBAND_DYNAMICS_TYPE_ID);
    let original = state.project.clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.), px(860.)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    let field = visual
        .debug_bounds(Box::leak(
            format!(
                "device-{}-parameter-{}",
                device.value(),
                MID_ABOVE_THRESH.value()
            )
            .into_boxed_str(),
        ))
        .expect("inline threshold");
    visual.simulate_click(field.center(), Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("-18.5");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let idle = |view: &EditorView| {
        view.worker_requests_pending == 0
            && view.pending_requests.is_empty()
            && view.device_panel.gesture_barriers.is_empty()
    };
    pump_until(&editor, cx, idle);
    editor.update(cx, |view, _| {
        let state = view
            .state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .state();
        assert_eq!(
            hex_engine::native_device_parameter(state, MID_ABOVE_THRESH).unwrap(),
            ParameterValue::Float(-18.5)
        );
        assert!(view.enqueue(Request::Undo));
    });
    pump_until(&editor, cx, idle);
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, original)
    });
}

#[gpui::test]
fn multiband_modulation_maps_the_inline_threshold_without_changing_its_base(
    cx: &mut TestAppContext,
) {
    use hex_devices::multiband_dynamics::{
        MULTIBAND_DYNAMICS_TYPE_ID, parameter::HIGH_BELOW_THRESH,
    };
    assert_modulation_mapping(
        cx,
        MULTIBAND_DYNAMICS_TYPE_ID,
        "lfo",
        hex_devices::modulation::lfo::TYPE_ID,
        &[HIGH_BELOW_THRESH],
    );
}
