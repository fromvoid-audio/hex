use super::*;

fn selector(value: String) -> &'static str {
    Box::leak(value.into_boxed_str())
}

#[gpui::test]
fn native_choice_popup_reserves_space_for_transport_and_enter_for_choices(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, device) = operator_navigation_tests::operator_fixture();
    assert_eq!(
        operator_parameter_value(&state, track, device, 601),
        ParameterValue::Choice(7)
    );
    let original = state.project.clone();
    let revision = state.revision;
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let link = visual
        .debug_bounds(selector(format!(
            "operator-preview-{}-route-link",
            device.value()
        )))
        .unwrap();
    visual.simulate_click(link.center(), Modifiers::default());
    visual.run_until_parked();
    let field_id = selector(format!("device-{}-parameter-601", device.value()));
    let popup_id = selector(format!("device-{}-parameter-601-popup", device.value()));
    let field = visual.debug_bounds(field_id).unwrap();
    visual.simulate_click(field.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds(popup_id).is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds(popup_id).is_none());
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
        assert_eq!(
            view.worker_requests_pending, 0,
            "popup cancel does not stop transport"
        );
        assert!(view.pending_requests.is_empty());
    });
    editor.update(cx, |view, _| view.test_probes.last_transport_command = None);
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    assert!(visual.debug_bounds(popup_id).is_none());
    editor.update(cx, |view, _| {
        assert!(view.test_probes.last_transport_command.take().is_some());
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
    });
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("space").unwrap(),
        is_held: true,
    });
    editor.read_with(cx, |view, _| {
        assert!(view.test_probes.last_transport_command.is_none())
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds(popup_id).is_some());
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    assert!(visual.debug_bounds(popup_id).is_some());
    editor.read_with(cx, |view, _| {
        assert!(view.test_probes.last_transport_command.is_some())
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    visual.simulate_keystrokes("up");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
        assert_eq!(view.worker_requests_pending, 0);
        assert!(view.pending_requests.is_empty());
    });
    assert!(visual.debug_bounds(popup_id).is_some());
    visual.simulate_keystrokes("enter");
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0
            && view.state.as_ref().is_some_and(|state| {
                operator_parameter_value(state, track, device, 601) == ParameterValue::Choice(6)
            })
    });
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, revision + 1);
        assert_eq!(
            view.device_panel.operator_pages[&device].page,
            operator_panel::OperatorPage::Envelope
        );
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        view.worker_requests_pending == 0
            && view
                .state
                .as_ref()
                .is_some_and(|state| state.project == original)
    });
}
