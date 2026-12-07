use super::*;
use gpui::{Empty, Render, TestAppContext, VisualTestContext};
use std::{cell::RefCell, rc::Rc};

struct Root(Entity<BarEditor>);
impl Render for Root {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(div().w(px(320.0)).h(px(80.0)).child(self.0.clone()))
    }
}

#[gpui::test]
fn right_stroke_reports_all_crossed_columns_and_its_own_terminal(cx: &mut TestAppContext) {
    let bootstrap = cx.add_window(|_, _| Empty);
    let handle = *bootstrap;
    let bars = cx
        .update_window(handle, |_, window, cx| {
            let bars = cx.new(|cx| BarEditor::new(cx, "bars", crate::tests::STYLE));
            bars.update(cx, |bars, cx| bars.set_values([0.8; 64], 8, cx).unwrap());
            window.replace_root(cx, |_, _| Root(bars.clone()));
            bars
        })
        .unwrap();
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured = events.clone();
    let _subscription = cx
        .update(|app| app.subscribe(&bars, move |_, event, _| captured.borrow_mut().push(*event)));
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual.debug_bounds("bars").unwrap();
    let at = |column: f32, value: f32| {
        point(
            bounds.left() + bounds.size.width * (column + 0.5) / 8.0,
            bounds.bottom() - bounds.size.height * value,
        )
    };
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    visual.simulate_mouse_down(at(2.0, 0.8), MouseButton::Right, shift);
    assert_eq!(events.borrow()[0].columns, [2, 2]);
    visual.simulate_mouse_move(at(7.0, 0.9), Some(MouseButton::Right), shift);
    visual.simulate_mouse_up(at(7.0, 0.9), MouseButton::Left, shift);
    assert_eq!(
        events.borrow().len(),
        2,
        "unrelated release cannot end a right stroke"
    );
    visual.simulate_mouse_up(at(-2.0, 0.3), MouseButton::Right, shift);
    let reported = events.borrow();
    assert_eq!(
        reported.iter().map(|e| e.phase).collect::<Vec<_>>(),
        [
            BarEditorPhase::Begin,
            BarEditorPhase::Change,
            BarEditorPhase::Commit
        ]
    );
    assert_eq!(reported[1].columns, [2, 7]);
    assert_eq!(reported[2].columns, [0, 7]);
    assert!(
        reported
            .iter()
            .all(|e| matches!(e.mode, BarEditorMode::Clear) && e.position[1] == 0.0)
    );
    drop(reported);
    events.borrow_mut().clear();

    // Paint still supplies its pointer value; a lost button cancels clearing.
    visual.simulate_mouse_down(at(1.0, 0.75), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(at(1.0, 0.75), MouseButton::Left, Modifiers::default());
    assert!(matches!(events.borrow()[0].mode, BarEditorMode::Paint));
    assert_eq!(events.borrow()[0].position[1], 0.75);
    visual.simulate_mouse_down(at(3.0, 0.2), MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_move(at(4.0, 0.2), None, Modifiers::default());
    assert_eq!(
        events.borrow().last().unwrap().phase,
        BarEditorPhase::Cancel
    );
    visual.simulate_mouse_down(at(3.0, 0.2), MouseButton::Right, Modifiers::default());
    visual.simulate_keystrokes("escape");
    assert_eq!(
        events.borrow().last().unwrap().phase,
        BarEditorPhase::Cancel
    );
    visual.simulate_mouse_down(at(3.0, 0.2), MouseButton::Right, Modifiers::default());
    bars.update(cx, |bars, cx| bars.set_enabled(false, cx));
    assert_eq!(
        events.borrow().last().unwrap().phase,
        BarEditorPhase::Cancel
    );
    let count = events.borrow().len();
    visual.run_until_parked();
    visual.simulate_mouse_up(at(7.0, 0.0), MouseButton::Right, Modifiers::default());
    for button in [MouseButton::Left, MouseButton::Right] {
        visual.simulate_mouse_down(at(0.0, 0.5), button, Modifiers::default());
        visual.simulate_mouse_up(at(0.0, 0.5), button, Modifiers::default());
    }
    visual.simulate_keystrokes("up");
    assert_eq!(events.borrow().len(), count);
}

#[gpui::test]
fn bar_editor_propagates_idle_escape_and_ignores_modified_arrows(cx: &mut TestAppContext) {
    use std::cell::Cell;

    struct EscapeRoot {
        bars: Entity<BarEditor>,
        escapes: Rc<Cell<usize>>,
    }
    impl Render for EscapeRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let escapes = self.escapes.clone();
            div()
                .size_full()
                .on_key_down(move |event, _, _| {
                    if event.keystroke.key == "escape" {
                        escapes.set(escapes.get() + 1);
                    }
                })
                .child(div().w(px(320.0)).h(px(80.0)).child(self.bars.clone()))
        }
    }

    let escapes = Rc::new(Cell::new(0));
    let bootstrap = cx.add_window(|_, _| Empty);
    let handle = *bootstrap;
    let bars = cx
        .update_window(handle, |_, window, cx| {
            let bars = cx.new(|cx| BarEditor::new(cx, "bars", crate::tests::STYLE));
            bars.update(cx, |bars, cx| bars.set_values([0.5; 64], 8, cx).unwrap());
            let root_escapes = escapes.clone();
            window.replace_root(cx, |_, _| EscapeRoot {
                bars: bars.clone(),
                escapes: root_escapes,
            });
            bars
        })
        .unwrap();
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured = events.clone();
    let _subscription = cx
        .update(|app| app.subscribe(&bars, move |_, event, _| captured.borrow_mut().push(*event)));
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    visual.update(|window, cx| bars.read(cx).focus.focus(window));

    // Idle Escape propagates to parent instead of being swallowed.
    visual.simulate_keystrokes("escape");
    assert_eq!(escapes.get(), 1);

    // Modified arrow shortcuts are ignored.
    for key in ["cmd-right", "alt-up", "shift-down", "ctrl-left"] {
        visual.simulate_keystrokes(key);
    }
    assert!(events.borrow().is_empty());
    assert_eq!(bars.read_with(cx, |b, _| b.selected), 0);

    // Active drag consumes Escape and cancels cleanly.
    let bounds = visual.debug_bounds("bars").unwrap();
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("escape");
    assert_eq!(escapes.get(), 1, "active bar drag must consume Escape");
    assert_eq!(
        events.borrow().last().unwrap().phase,
        BarEditorPhase::Cancel
    );
}

#[gpui::test]
fn release_pointer_capture_clears_drag_without_cancel(cx: &mut TestAppContext) {
    let handle = cx.add_window(|_, cx| {
        let mut bars = BarEditor::new(cx, "bars", crate::tests::STYLE);
        bars.set_values([0.5; 64], 8, cx).unwrap();
        bars
    });
    let bars = handle.entity(cx).unwrap();
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured = events.clone();
    let _subscription = cx
        .update(|app| app.subscribe(&bars, move |_, event, _| captured.borrow_mut().push(*event)));
    let mut visual = VisualTestContext::from_window(handle.into(), cx);
    visual.simulate_resize(gpui::size(px(320.0), px(80.0)));
    visual.run_until_parked();

    let bounds = visual.debug_bounds("bars").unwrap();
    let start = bounds.center();
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        start + point(px(12.0), px(-10.0)),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    visual.run_until_parked();
    let before = events.borrow().len();
    assert!(before >= 1);

    bars.update(&mut visual, |b, cx| b.release_pointer_capture(cx));
    visual.simulate_mouse_move(
        start + point(px(24.0), px(-20.0)),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    visual.simulate_mouse_up(
        start + point(px(24.0), px(-20.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();

    assert_eq!(events.borrow().len(), before);
    assert!(
        events
            .borrow()
            .iter()
            .all(|event| event.phase != BarEditorPhase::Cancel)
    );
}

#[gpui::test]
fn escape_cancels_active_bar_drag_and_propagates_when_idle(cx: &mut TestAppContext) {
    gpui::actions!(bar_escape_host, [HostEscape]);
    struct EscapeHost {
        bars: Entity<BarEditor>,
        host_escapes: usize,
    }
    impl Render for EscapeHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .key_context("bar_escape_host")
                .on_action(cx.listener(|host, _: &HostEscape, _, cx| {
                    host.host_escapes += 1;
                    cx.stop_propagation();
                }))
                .child(div().w(px(320.0)).h(px(80.0)).child(self.bars.clone()))
        }
    }

    cx.update(|cx| {
        cx.bind_keys([gpui::KeyBinding::new(
            "escape",
            HostEscape,
            Some("bar_escape_host"),
        )]);
    });
    cx.update(bind_bar_editor_keys);

    let bootstrap = cx.add_window(|_, _| Empty);
    let handle = *bootstrap;
    let (bars, host) = cx
        .update_window(handle, |_, window, cx| {
            let bars = cx.new(|cx| BarEditor::new(cx, "bars-esc", crate::tests::STYLE));
            bars.update(cx, |bars, cx| bars.set_values([0.5; 64], 8, cx).unwrap());
            let host = window.replace_root(cx, |_, _| EscapeHost {
                bars: bars.clone(),
                host_escapes: 0,
            });
            (bars, host)
        })
        .unwrap();
    let events = Rc::new(RefCell::new(Vec::new()));
    let captured = events.clone();
    let _sub = cx
        .update(|app| app.subscribe(&bars, move |_, event, _| captured.borrow_mut().push(*event)));

    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual.debug_bounds("bars-esc").unwrap();
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(bars.read_with(cx, |b, _| b.drag.is_some()));

    // Escape during drag cancels the BarEditor drag without triggering host Escape.
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(bars.read_with(cx, |b, _| b.drag.is_none()));
    assert_eq!(
        events.borrow().last().map(|e| e.phase),
        Some(BarEditorPhase::Cancel)
    );
    assert_eq!(
        host.read_with(cx, |h, _| h.host_escapes),
        0,
        "Escape during active BarEditor drag must not leak to host action"
    );

    // Idle Escape propagates to host Escape.
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_eq!(
        host.read_with(cx, |h, _| h.host_escapes),
        1,
        "idle Escape on BarEditor must propagate to host action"
    );
}
