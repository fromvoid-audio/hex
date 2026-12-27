use super::*;
use hex_lattice_contract::ParameterId;

fn bounds(visual: &mut VisualTestContext, id: String) -> gpui::Bounds<gpui::Pixels> {
    let id = Box::leak(id.into_boxed_str());
    visual
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"))
}

fn reveal_effect(visual: &mut VisualTestContext, editor: &gpui::Entity<EditorView>, d: u64) {
    let left = bounds(visual, format!("device-body-{d}")).left();
    editor.update(visual, |view, cx| {
        let scroll = &view.device_panel.chain_window.scroll;
        scroll.set_offset(point(scroll.offset().x - left + px(210.), px(0.)));
        cx.notify();
    });
    visual.run_until_parked();
}

fn click(visual: &mut VisualTestContext, id: String) {
    let target = bounds(visual, id);
    visual.simulate_click(target.center(), Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn wave_bank_switches_views_and_reaches_every_control_without_changing_the_project(
    cx: &mut TestAppContext,
) {
    let (service, state, track, device) =
        actor_native_effect_fixture(hex_devices::wave_bank::TYPE_ID);
    let original = state.project.clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1150.), px(730.)));
    visual.run_until_parked();
    let d = device.value();
    reveal_effect(&mut visual, &editor, d);
    let body = bounds(&mut visual, format!("device-body-{d}"));
    let curve = bounds(&mut visual, format!("wave-curve-{d}"));
    assert!(
        curve.size.width >= px(214.) && curve.size.height >= px(90.),
        "{curve:?}, body {body:?}"
    );
    click(&mut visual, format!("wave-bars-tab-{d}"));
    assert_eq!(bounds(&mut visual, format!("wave-bars-{d}")), curve);
    for oscillator in 0..3 {
        click(&mut visual, format!("wave-oscillator-{d}-{oscillator}"));
        let mut mounted = vec![curve];
        for id in (1..=24).chain(25 + 8 * oscillator..=32 + 8 * oscillator) {
            let control = bounds(&mut visual, format!("device-{d}-parameter-{id}"));
            assert!(
                body.contains(&control.center())
                    && control.left() >= body.left()
                    && control.right() <= body.right()
                    && control.top() >= body.top()
                    && control.bottom() <= body.bottom(),
                "parameter {id} {control:?} in {body:?}"
            );
            assert!(
                mounted.iter().all(|other| other.right() <= control.left()
                    || other.left() >= control.right()
                    || other.top() >= control.bottom()
                    || other.bottom() <= control.top()),
                "overlap at {id} {control:?}"
            );
            mounted.push(control);
        }
    }
    editor.read_with(cx, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, original)
    });
}

#[gpui::test]
fn wave_bank_routes_clicks_and_exact_values_through_project_history(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (service, state, track, device) =
        actor_native_effect_fixture(hex_devices::wave_bank::TYPE_ID);
    let original = state.project.clone();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1430.), px(800.)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    let idle = |v: &EditorView| {
        v.worker_requests_pending == 0
            && v.pending_requests.is_empty()
            && v.device_panel.gesture_barriers.is_empty()
    };
    let d = device.value();
    reveal_effect(&mut visual, &editor, d);
    let check = |cx: &mut TestAppContext, id, value| {
        pump_until(&editor, cx, idle);
        editor.read_with(cx, |v, _| {
            assert_eq!(
                parameter_value(
                    v.state.as_ref().unwrap(),
                    track,
                    device,
                    ParameterId::from_static(id)
                ),
                ParameterValue::Float(value)
            )
        });
    };
    click(&mut visual, format!("device-{d}-parameter-5"));
    check(cx, 5, 1.);
    click(&mut visual, format!("wave-oscillator-{d}-2"));
    click(&mut visual, format!("device-{d}-parameter-41"));
    click(&mut visual, format!("device-{d}-parameter-41-option-2"));
    check(cx, 41, 2.);
    enter_typed_value(&mut visual, device, ParameterId::from_static(9), "-37");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    check(cx, 9, -37.);
    for _ in 0..3 {
        editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
        pump_until(&editor, cx, idle);
    }
    editor.read_with(cx, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, original)
    });
}
