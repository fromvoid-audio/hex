use super::*;
use hex_devices::filter_delay::{FILTER_DELAY_TYPE_ID, parameter::*};

#[gpui::test]
fn three_taps_fit_and_edit_independently(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device) = actor_native_effect_fixture(FILTER_DELAY_TYPE_ID);
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.), px(700.)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    let mut bounds = |name: String| {
        visual
            .debug_bounds(Box::leak(name.clone().into_boxed_str()))
            .unwrap_or_else(|| panic!("missing {name}"))
    };
    let body = bounds(format!("device-body-{}", device.value()));
    let echoes = bounds(format!("filter-delay-echoes-{}", device.value()));
    let bands = bounds(format!("filter-delay-bands-{}", device.value()));
    assert!(echoes.bottom() <= bands.top());
    for plot in [echoes, bands] {
        assert!(plot.left() >= body.left() && plot.right() <= body.right());
        assert!(plot.top() >= body.top() && plot.bottom() <= body.bottom());
        assert!(plot.size.width >= px(180.) && plot.size.height >= px(60.));
    }
    let mut fields = Vec::new();
    for id in 1..=22 {
        let field = bounds(format!("device-{}-parameter-{id}", device.value()));
        assert!(
            field.left() >= body.left()
                && field.right() <= body.right()
                && field.top() >= body.top()
                && field.bottom() <= body.bottom(),
            "control {id} outside the card at {field:?}"
        );
        assert!(
            fields.iter().all(|other| !field.intersects(other)),
            "control {id} overlaps"
        );
        fields.push(field);
        assert!(!field.intersects(&echoes) && !field.intersects(&bands));
    }
    for row in 1..=7 {
        let [left, sum, right] = [row, row + 7, row + 14].map(|i| fields[i]);
        assert_eq!(left.top(), sum.top());
        assert_eq!(sum.top(), right.top());
        assert!(left.right() < sum.left() && sum.right() < right.left());
    }
    editor.read_with(cx, |view, app| {
        for (parameter, expected) in [
            (DRY_DB, "0 db"),
            (L_TIME_MS, "180 ms"),
            (C_FEEDBACK, "35%"),
            (R_FILTER_FREQ, "3.6 khz"),
            (L_PAN, "80 l"),
            (C_PAN, "c"),
            (R_PAN, "80 r"),
        ] {
            let key = ParameterKey { device, parameter };
            let ParameterControl::Float { entity, .. } = &view.device_panel.controls[&key] else {
                panic!("expected numeric control")
            };
            assert_eq!(entity.read(app).display_text(), expected);
        }
    });
    for (id, text, value) in [
        (R_FILTER_FREQ, "4.5 khz", 4500.),
        (R_TIME_MS, "312.5 ms", 312.5),
        (R_FEEDBACK, "42%", 0.42),
        (R_PAN, "25 l", -0.25),
        (DRY_DB, "-3 db", -3.),
    ] {
        enter_typed_value(&mut visual, device, id, text);
        editor.read_with(cx, |view, app| {
            let key = ParameterKey {
                device,
                parameter: id,
            };
            let ParameterControl::Float { entity, .. } = &view.device_panel.controls[&key] else {
                panic!("expected numeric control")
            };
            assert!(
                entity.read(app).is_editing(),
                "could not focus {id:?} in {body:?}"
            );
        });
        visual.simulate_keystrokes("enter");
        pump_until(&editor, cx, |view| {
            parameter_value(view.state.as_ref().unwrap(), track, device, id)
                == ParameterValue::Float(value)
        });
    }
    click_toggle(&mut visual, device, R_ON);
    pump_until(&editor, cx, |view| {
        !bool_value(view.state.as_ref().unwrap(), track, device, R_ON)
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        bool_value(view.state.as_ref().unwrap(), track, device, R_ON)
    });
    editor.read_with(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        for (id, expected) in [
            (L_TIME_MS, 180.),
            (C_TIME_MS, 360.),
            (R_TIME_MS, 312.5),
            (L_FEEDBACK, 0.35),
            (C_PAN, 0.),
            (R_PAN, -0.25),
        ] {
            assert_eq!(
                parameter_value(state, track, device, id),
                ParameterValue::Float(expected)
            );
        }
    });
}
