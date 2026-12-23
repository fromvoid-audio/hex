use super::*;
use gpui::{AppContext, Modifiers, TestAppContext, VisualTestContext};
use std::{cell::RefCell, rc::Rc};

#[gpui::test]
fn plugin_text_navigation_and_deletion_keep_graphemes_whole(cx: &mut TestAppContext) {
    let (handle, control) =
        crate::tests::open_numeric_control(cx, NumericControlKind::HorizontalSlider);
    let source = "e\u{301}👩🏽‍🎤🇫🇷Z";
    control.update(cx, |control, cx| {
        control.set_deferred_text(true, cx);
        control.set_external_display(0.0, source, cx).unwrap();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let field = visual.debug_bounds("test-control-value").unwrap().center();
    visual.simulate_click(field, Modifiers::default());
    visual.simulate_keystrokes("home right delete");
    control.read_with(cx, |control, _| {
        assert_eq!(control.display_text(), "e\u{301}🇫🇷Z")
    });
    visual.simulate_keystrokes("end left backspace");
    control.read_with(cx, |control, _| {
        assert_eq!(control.display_text(), "e\u{301}Z")
    });
    visual.simulate_keystrokes("shift-left");
    visual.simulate_input("A");
    control.read_with(cx, |control, _| assert_eq!(control.display_text(), "AZ"));
}

#[gpui::test]
fn plain_arrows_collapse_numeric_text_selections_before_typing(cx: &mut TestAppContext) {
    let (handle, control) =
        crate::tests::open_numeric_control(cx, NumericControlKind::HorizontalSlider);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let field = visual.debug_bounds("test-control-value").unwrap().center();
    visual.simulate_click(field, Modifiers::default());
    visual.simulate_input("12345");
    visual.simulate_keystrokes("secondary-a left");
    visual.simulate_input("0");
    assert_eq!(
        control.read_with(cx, |c, _| c.display_text().to_owned()),
        "012345"
    );
    visual.simulate_keystrokes("right right shift-left shift-left right");
    visual.simulate_input("9");
    assert_eq!(
        control.read_with(cx, |c, _| c.display_text().to_owned()),
        "0129345"
    );
}

#[gpui::test]
fn enter_only_applies_rounded_digits_after_explicit_input(cx: &mut TestAppContext) {
    let (handle, control) =
        crate::tests::open_numeric_control(cx, NumericControlKind::HorizontalSlider);
    control.update(cx, |control, cx| {
        control.set_external_value(0.1234, cx).unwrap();
        control.set_commit_unchanged_text(true);
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&events);
    let _subscription = cx.update(|cx| {
        cx.subscribe(&control, move |_, event: &NumericControlEvent, _| {
            observed.borrow_mut().push(event.phase);
        })
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let readout = visual.debug_bounds("test-control-value").unwrap().center();
    visual.simulate_click(readout, Modifiers::default());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    control.read_with(cx, |control, _| {
        assert!(!control.is_editing());
        assert_eq!(control.value(), 0.1234);
    });
    assert!(events.borrow().is_empty());

    visual.simulate_click(readout, Modifiers::default());
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input("0.12");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(control.read_with(cx, |control, _| control.value()), 0.12);
    assert_eq!(
        *events.borrow(),
        [
            NumericEventPhase::Begin,
            NumericEventPhase::Change,
            NumericEventPhase::Commit
        ]
    );
}

#[gpui::test]
fn deferred_text_keeps_drafts_and_ignores_stale_replies(cx: &mut TestAppContext) {
    let (handle, control) =
        crate::tests::open_numeric_control(cx, NumericControlKind::HorizontalSlider);
    control.update(cx, |control, cx| {
        assert!(control.set_external_display(0.0, "Unity dB", cx).is_err());
        control.set_deferred_text(true, cx);
        let mut style = crate::tests::STYLE;
        style.text_case = crate::TextCase::Lowercase;
        control.set_external_style(style, cx).unwrap();
        control.set_external_display(0.0, "Unity dB", cx).unwrap();
    });
    let requests = Rc::new(RefCell::new(Vec::<NumericTextRequest>::new()));
    let events = Rc::new(RefCell::new(Vec::<NumericControlEvent>::new()));
    let observed_requests = Rc::clone(&requests);
    let observed_events = Rc::clone(&events);
    let _request_subscription = cx.update(|cx| {
        cx.observe(&control, move |control, cx| {
            if let Some(request) =
                control.update(cx, |control, _| control.take_deferred_text_request())
            {
                observed_requests.borrow_mut().push(request);
            }
        })
    });
    let _event_subscription = cx.update(|cx| {
        cx.subscribe(&control, move |_, event: &NumericControlEvent, _| {
            observed_events.borrow_mut().push(event.clone());
        })
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    assert_eq!(
        control.read_with(cx, |control, _| control.value_string()),
        "Unity dB"
    );
    let value = visual.debug_bounds("test-control-value").unwrap();
    visual.simulate_click(value.center(), Modifiers::default());
    assert_eq!(
        control.read_with(cx, |control, _| control.display_text().to_owned()),
        "Unity dB"
    );
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input("Double dB");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let first = requests.borrow()[0].clone();
    assert_eq!(first.text, "Double dB");
    assert!(events.borrow().is_empty());
    assert_eq!(control.read_with(cx, |control, _| control.value()), 0.0);
    control.update(cx, |control, cx| {
        control
            .set_external_display(0.0, "Refreshed dB", cx)
            .unwrap();
        assert_eq!(control.display_text(), "Double dB");
        assert!(control.prepare_finish_edit_for_owner(cx).is_err());
    });
    assert!(
        control
            .update(cx, |control, cx| control.finish_edit(cx))
            .is_err()
    );
    assert_eq!(
        requests.borrow().len(),
        1,
        "blur cannot duplicate the pending request"
    );
    control.update(cx, |control, cx| {
        assert!(
            control
                .resolve_deferred_text(&first.id, None, None, cx)
                .unwrap()
        );
        assert!(control.is_editing());
        assert!(control.invalid_text);
        assert_eq!(control.display_text(), "Double dB");
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let second = requests.borrow()[1].clone();
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input("Half dB");
    control.update(cx, |control, cx| {
        assert!(
            !control
                .resolve_deferred_text(&second.id, Some(0.5), None, cx)
                .unwrap()
        );
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let third = requests.borrow()[2].clone();
    assert_eq!(third.text, "Half dB");
    control.update(cx, |control, cx| {
        assert!(
            control
                .resolve_deferred_text(&third.id, Some(0.5), Some("Half dB"), cx)
                .unwrap()
        );
        assert!(
            !control
                .resolve_deferred_text(&third.id, Some(0.7), None, cx)
                .unwrap()
        );
        assert!(!control.is_editing());
        assert_eq!(control.value(), 0.5);
        assert_eq!(control.value_string(), "Half dB");
    });
    visual.run_until_parked();
    assert_eq!(
        events
            .borrow()
            .iter()
            .map(|event| event.phase)
            .collect::<Vec<_>>(),
        [
            NumericEventPhase::Begin,
            NumericEventPhase::Change,
            NumericEventPhase::Commit
        ]
    );
}

#[gpui::test]
fn deferred_text_cancel_revokes_reply_and_unedited_blur_is_not_an_edit(cx: &mut TestAppContext) {
    let (handle, control) =
        crate::tests::open_numeric_control(cx, NumericControlKind::HorizontalSlider);
    control.update(cx, |control, cx| {
        control.set_deferred_text(true, cx);
        control.set_external_display(0.0, "Unity", cx).unwrap();
    });
    let requests = Rc::new(RefCell::new(Vec::<NumericTextRequest>::new()));
    let observed = Rc::clone(&requests);
    let _subscription = cx.update(|cx| {
        cx.observe(&control, move |control, cx| {
            if let Some(request) =
                control.update(cx, |control, _| control.take_deferred_text_request())
            {
                observed.borrow_mut().push(request);
            }
        })
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let value = visual.debug_bounds("test-control-value").unwrap();
    visual.simulate_click(value.center(), Modifiers::default());
    control.update(cx, |control, cx| {
        let unchanged = control.prepare_finish_edit_for_owner(cx).unwrap().unwrap();
        assert!(!unchanged.explicit_edit);
        control.accept_finish_edit_for_owner(unchanged, cx);
    });
    assert!(requests.borrow().is_empty());
    visual.simulate_click(value.center(), Modifiers::default());
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input("-3 dB");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let request = requests.borrow()[0].clone();
    visual.simulate_keystrokes("escape");
    control.update(cx, |control, cx| {
        assert!(
            !control
                .resolve_deferred_text(&request.id, Some(0.5), None, cx)
                .unwrap()
        );
        assert!(!control.is_editing());
        assert_eq!(control.value(), 0.0);
        assert_eq!(control.value_string(), "Unity");
    });
    visual.simulate_click(value.center(), Modifiers::default());
    visual.simulate_keystrokes("secondary-a");
    let unicode = "漢".repeat(100);
    visual.simulate_input(&unicode);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(requests.borrow()[1].text, unicode);
    let replaced = requests.borrow()[1].id.clone();
    control.update(cx, |control, cx| {
        // The owner uses cancellation when its source is replaced or removed.
        control.cancel(cx);
        assert!(
            !control
                .resolve_deferred_text(&replaced, Some(0.3), None, cx)
                .unwrap()
        );
        assert_eq!(control.value(), 0.0);
    });
    visual.simulate_click(value.center(), Modifiers::default());
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input("draft");
    control.update(cx, |control, _| {
        control.edit.set_marked_for_test(Some(0..1))
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(requests.borrow().len(), 2, "marked input is not submitted");
    control.update(cx, |control, cx| {
        assert!(control.finish_edit(cx).is_err());
        assert!(control.prepare_finish_edit_for_owner(cx).is_err());
        control.edit.set_marked_for_test(None);
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(requests.borrow()[2].text, "draft");
}

#[gpui::test]
fn edit_state_tracks_text_draft_through_commit_and_cancel(cx: &mut TestAppContext) {
    let (handle, control) =
        crate::tests::open_numeric_control(cx, NumericControlKind::HorizontalSlider);
    let state = control.read_with(cx, |control, _| control.edit_state());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    assert!(!state.is_editing());
    let value = visual.debug_bounds("test-control-value").unwrap();
    visual.simulate_click(value.center(), Modifiers::default());
    assert!(state.is_editing());
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input("invalid");
    visual.simulate_keystrokes("enter");
    assert!(state.is_editing(), "invalid text remains a draft");
    visual.simulate_keystrokes("escape");
    assert!(!state.is_editing());
    visual.simulate_click(value.center(), Modifiers::default());
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input("0.5");
    visual.simulate_keystrokes("enter");
    assert!(!state.is_editing(), "a valid commit retires the draft");
}

#[gpui::test]
fn edit_state_handle_does_not_keep_the_control_alive(cx: &mut TestAppContext) {
    let control = cx.new(|cx| {
        let spec = NumericSpec::new(
            0.0,
            1.0,
            0.5,
            crate::NumericScale::Linear,
            2,
            None::<String>,
        )
        .unwrap();
        NumericControl::new(
            cx,
            "state",
            "state",
            NumericControlKind::HorizontalSlider,
            spec,
            0.5,
            crate::tests::STYLE,
        )
        .unwrap()
    });
    let state = control.read_with(cx, |control, _| control.edit_state());
    control.update(cx, |control, _| control.editing.0.set(true));
    assert!(state.is_editing());
    drop(control);
    cx.update(|_| {});
    assert!(
        !state.is_editing(),
        "the handle does not retain the control"
    );
}

#[gpui::test]
fn strict_numeric_field_ignores_invalid_chars_reverts_on_blur_and_resets_to_updated_default(
    cx: &mut TestAppContext,
) {
    cx.update(bind_numeric_control_keys);
    let spec = NumericSpec::new(
        0.0,
        2.0,
        0.25,
        crate::NumericScale::LinearAmplitudeDecibels,
        1,
        Some("db"),
    )
    .unwrap();
    let control = cx.new(|cx| {
        NumericControl::from_config(
            cx,
            NumericControlConfig::new(
                "strict-gain",
                "track volume",
                NumericControlPresentation::FilledSlider,
                spec,
                1.0,
                crate::tests::STYLE,
            )
            .unwrap()
            .with_double_click_reset()
            .with_strict_numeric_text()
            .with_revert_invalid_on_blur(),
        )
    });
    let events = Rc::new(RefCell::new(Vec::<NumericControlEvent>::new()));
    let observed = Rc::clone(&events);
    let _subscription = cx.update(|cx| {
        cx.subscribe(&control, move |_, event: &NumericControlEvent, _| {
            observed.borrow_mut().push(event.clone());
        })
    });
    struct Host {
        control: Entity<NumericControl>,
    }
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .flex_col()
                .gap_4()
                .child(div().w(px(100.0)).h(px(18.0)).child(self.control.clone()))
                .child(
                    div()
                        .debug_selector(|| "outside-target".into())
                        .w(px(100.0))
                        .h(px(40.0)),
                )
        }
    }
    let handle = cx.add_window(|_, _| Host {
        control: control.clone(),
    });
    let mut visual = VisualTestContext::from_window(*handle, cx);
    visual.run_until_parked();

    let field = visual.debug_bounds("strict-gain-value").unwrap().center();
    let outside = visual.debug_bounds("outside-target").unwrap().center();

    // Double-clicking an untouched gain field resets it to spec.default() (0.25).
    for click_count in [1, 2] {
        visual.simulate_event(gpui::MouseDownEvent {
            position: field,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count,
            first_mouse: false,
        });
        visual.simulate_event(gpui::MouseUpEvent {
            position: field,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count,
        });
    }
    visual.run_until_parked();
    control.read_with(cx, |c, _| {
        assert!(!c.is_editing());
        assert_eq!(c.value(), 0.25);
    });
    assert_eq!(
        events.borrow().iter().map(|e| e.phase).collect::<Vec<_>>(),
        [
            NumericEventPhase::Begin,
            NumericEventPhase::Change,
            NumericEventPhase::Commit
        ]
    );

    // Updating the control's default (e.g. from Settings) changes the double-click reset target.
    events.borrow_mut().clear();
    control.update(cx, |c, cx| {
        c.set_default(0.5, cx).unwrap();
    });
    for click_count in [1, 2] {
        visual.simulate_event(gpui::MouseDownEvent {
            position: field,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count,
            first_mouse: false,
        });
        visual.simulate_event(gpui::MouseUpEvent {
            position: field,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count,
        });
    }
    visual.run_until_parked();
    assert_eq!(control.read_with(cx, |c, _| c.value()), 0.5);

    // Definite invalid characters are hard-ignored without altering the draft or setting invalid_text.
    events.borrow_mut().clear();
    visual.simulate_click(field, Modifiers::default());
    let before = control.read_with(cx, |c, _| c.display_text().to_owned());
    for bad in ["a", "x", "b", "d", "!", "invalid", "🎹"] {
        visual.simulate_input(bad);
        control.read_with(cx, |c, _| {
            assert_eq!(c.display_text(), before, "input {bad:?} must be ignored");
            assert!(!c.invalid_text);
            assert!(c.is_editing());
        });
    }

    // Valid prefix characters work (`-6 db`), and stray letters afterward are ignored.
    visual.simulate_input("-6");
    visual.simulate_input("z");
    assert_eq!(
        control.read_with(cx, |c, _| c.display_text().to_owned()),
        "-6"
    );
    visual.simulate_input(" db");
    visual.simulate_input("q");
    assert_eq!(
        control.read_with(cx, |c, _| c.display_text().to_owned()),
        "-6 db"
    );

    // Out-of-range or incomplete draft reverts cleanly to the canonical value on blur.
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input("+100 db");
    visual.simulate_keystrokes("enter");
    control.read_with(cx, |c, _| {
        assert!(c.is_editing());
        assert!(c.invalid_text);
        assert_eq!(c.value(), 0.5);
    });
    visual.simulate_click(outside, Modifiers::default());
    visual.run_until_parked();
    control.read_with(cx, |c, _| {
        assert!(!c.is_editing(), "blur must exit edit mode on invalid draft");
        assert!(!c.invalid_text);
        assert_eq!(c.value(), 0.5);
        assert_eq!(c.display_text(), "-6.0 db");
    });
    assert!(events.borrow().is_empty());

    // Incomplete `-` draft also reverts cleanly on blur.
    visual.simulate_click(field, Modifiers::default());
    visual.simulate_input("-");
    visual.simulate_click(outside, Modifiers::default());
    visual.run_until_parked();
    control.read_with(cx, |c, _| {
        assert!(!c.is_editing());
        assert!(!c.invalid_text);
        assert_eq!(c.value(), 0.5);
    });
}

#[gpui::test]
fn deferred_text_edit_on_blur_with_revert_invalid_stays_pending_until_host_resolves(
    cx: &mut TestAppContext,
) {
    let spec =
        NumericSpec::new(0.0, 1.0, 0.5, crate::NumericScale::Linear, 2, None::<&str>).unwrap();
    let control = cx.new(|cx| {
        let mut control = NumericControl::from_config(
            cx,
            NumericControlConfig::new(
                "deferred-blur",
                "deferred param",
                NumericControlPresentation::FilledSlider,
                spec,
                0.25,
                crate::tests::STYLE,
            )
            .unwrap()
            .with_revert_invalid_on_blur(),
        );
        control.set_deferred_text(true, cx);
        control
    });
    let events = Rc::new(RefCell::new(Vec::<NumericControlEvent>::new()));
    let observed = Rc::clone(&events);
    let _subscription = cx.update(|cx| {
        cx.subscribe(&control, move |_, event: &NumericControlEvent, _| {
            observed.borrow_mut().push(event.clone());
        })
    });
    struct Host {
        control: Entity<NumericControl>,
    }
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .flex_col()
                .gap_4()
                .child(div().w(px(100.0)).h(px(18.0)).child(self.control.clone()))
                .child(
                    div()
                        .debug_selector(|| "outside-deferred".into())
                        .w(px(100.0))
                        .h(px(40.0)),
                )
        }
    }
    let handle = cx.add_window(|_, _| Host {
        control: control.clone(),
    });
    let mut visual = VisualTestContext::from_window(*handle, cx);
    visual.run_until_parked();

    let field = visual.debug_bounds("deferred-blur-value").unwrap().center();
    let outside = visual.debug_bounds("outside-deferred").unwrap().center();

    visual.simulate_click(field, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_input("750 ms");
    visual.simulate_click(outside, Modifiers::default());
    visual.run_until_parked();

    // Blur must preserve the queued deferred text request rather than reverting it.
    let request = control.update(cx, |c, _| {
        assert!(
            c.is_editing(),
            "deferred edit must remain pending until host resolves"
        );
        assert!(!c.invalid_text);
        c.take_deferred_text_request()
    });
    let request = request.expect("deferred text request must remain queued after blur");
    assert_eq!(request.text, "750 ms");

    // Host resolves the deferred text -> commits cleanly and exits edit mode.
    let applied = control
        .update(cx, |c, cx| {
            c.resolve_deferred_text(&request.id, Some(0.75), Some("750 ms"), cx)
        })
        .unwrap();
    assert!(applied);
    control.read_with(cx, |c, _| {
        assert!(!c.is_editing());
        assert_eq!(c.value(), 0.75);
        assert_eq!(c.value_string(), "750 ms");
    });
    assert!(
        events
            .borrow()
            .iter()
            .any(|ev| ev.phase == NumericEventPhase::Commit && ev.value == 0.75)
    );
}

#[gpui::test]
fn idle_escape_propagates_and_escape_or_finish_edit_clears_pending_busy_press(
    cx: &mut TestAppContext,
) {
    cx.update(crate::bind_numeric_control_keys);
    let spec =
        NumericSpec::new(0.0, 1.0, 0.5, crate::NumericScale::Linear, 2, None::<&str>).unwrap();
    let control = cx.new(|cx| {
        NumericControl::from_config(
            cx,
            NumericControlConfig::new(
                "escape-busy",
                "escape busy",
                NumericControlPresentation::FilledSlider,
                spec,
                0.5,
                crate::tests::STYLE,
            )
            .unwrap(),
        )
    });
    let parent_escapes = Rc::new(Cell::new(0_usize));
    struct Host {
        control: Entity<NumericControl>,
        escapes: Rc<Cell<usize>>,
    }
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let escapes = self.escapes.clone();
            div()
                .size_full()
                .on_action(move |_: &crate::NumericEscape, _, _| {
                    escapes.set(escapes.get() + 1);
                })
                .child(div().w(px(100.0)).h(px(18.0)).child(self.control.clone()))
        }
    }
    let handle = cx.add_window(|_, _| Host {
        control: control.clone(),
        escapes: parent_escapes.clone(),
    });
    let mut visual = VisualTestContext::from_window(*handle, cx);
    visual.run_until_parked();

    // 1. When idle and focused, NumericEscape must propagate to ancestor handlers.
    visual.update(|window, cx| control.read(cx).focus_handle(cx).focus(window));
    visual.simulate_keystrokes("escape");
    assert_eq!(
        parent_escapes.get(),
        1,
        "idle NumericControl must propagate NumericEscape"
    );

    // 2. Active pending_busy_press is cleared by Escape (without propagating) and by finish_edit.
    let bounds = visual.debug_bounds("escape-busy").unwrap();
    control.update(cx, |c, cx| {
        c.set_availability(crate::ControlAvailability::Busy, cx);
    });
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    assert!(control.read_with(cx, |c, _| c.pending_busy_press.is_some()));

    visual.simulate_keystrokes("escape");
    assert!(
        control.read_with(cx, |c, _| c.pending_busy_press.is_none()),
        "Escape must clear pending_busy_press"
    );
    assert_eq!(
        parent_escapes.get(),
        1,
        "Escape clearing pending_busy_press must not propagate"
    );
    visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());

    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    assert!(control.read_with(cx, |c, _| c.pending_busy_press.is_some()));
    control.update(cx, |c, cx| c.finish_edit(cx).unwrap());
    assert!(
        control.read_with(cx, |c, _| c.pending_busy_press.is_none()),
        "finish_edit must clear pending_busy_press"
    );
}
