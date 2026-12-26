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
    let lanes = [2, 1, 0].map(|band| bounds(format!("multiband-lane-{id}-{band}")));
    for lane in lanes {
        assert_eq!(lane.left(), lanes[0].left());
        assert_eq!(lane.size, lanes[0].size);
        assert!(lane.size.width >= px(350.) && lane.size.height >= px(38.));
    }
    assert!(lanes[0].bottom() <= lanes[1].top() && lanes[1].bottom() <= lanes[2].top());
    for parameter in 1..=27 {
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
        if parameter >= 7 {
            let lane = lanes[2 - (parameter - 7) / 7];
            assert!(
                control.center().y >= lane.top() && control.center().y <= lane.bottom(),
                "{parameter}"
            );
        }
    }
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
    for (x, dx, dy, parameter) in [
        (0.5, 0.1, 0., HIGH_BELOW_THRESH),
        (0.15, 0., -50., HIGH_BELOW_RATIO),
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
            assert!((edited + 32.).abs() < 0.1, "{edited}");
        } else {
            assert!(edited > 1., "{edited}");
        }
        pump_until(&editor, cx, |view| match value(view, parameter) {
            ParameterValue::Float(v) if parameter == HIGH_BELOW_THRESH => (v + 32.).abs() < 0.1,
            ParameterValue::Float(v) => v > 1.,
            _ => false,
        });
        visual.run_until_parked();
    }
    editor.read_with(cx, |view, _| {
        assert_eq!(value(view, LOW_BELOW_THRESH), ParameterValue::Float(-40.));
        assert_eq!(value(view, HIGH_ABOVE_RATIO), ParameterValue::Float(1.));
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
