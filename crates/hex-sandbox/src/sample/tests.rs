//! GPUI tests for the sandbox sample fixtures.
use super::*;
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px};
use hex_ui_kit::theme;

#[gpui::test]
fn waveform_fixture_edits_amplitude_reuses_range_geometry_and_obeys_disabled_state(
    cx: &mut TestAppContext,
) {
    cx.update(bind_numeric_control_keys);
    for stereo in [false, true] {
        let prepared = Sample::prepare(
            Item {
                name: "waveform",
                category: "graphics",
                demo: Demo::Waveform(stereo),
            },
            &*cx,
        )
        .unwrap();
        let handle = cx.add_window(|_, cx| Sample::new(prepared, cx));
        let view = handle.root(cx).unwrap();
        let mut visual = VisualTestContext::from_window(*handle, cx);
        visual.update(|window, _| window.activate_window());
        visual.simulate_resize(gpui::size(px(640.0), px(720.0)));
        visual.run_until_parked();
        let retained = |cx: &TestAppContext| {
            view.read_with(cx, |sample, _| {
                sample.waveform_cache.borrow().retained().unwrap()
            })
        };
        let mut previous = retained(cx);
        assert_eq!(previous.channels().len(), if stereo { 2 } else { 1 });
        for index in [1, 0] {
            let before = view.read_with(cx, |sample, cx| sample.numbers[index].read(cx).value());
            let selector = if index == 1 {
                "sandbox-number-1-value"
            } else {
                "sandbox-number-0-value"
            };
            let bounds = visual.debug_bounds(selector).unwrap();
            visual.simulate_click(bounds.center(), Modifiers::default());
            // Compact readouts enter text editing on click; leave that draft
            // before exercising the control's focused numeric arrow action.
            visual.simulate_keystrokes("escape");
            visual.simulate_keystrokes("up");
            visual.run_until_parked();
            view.read_with(cx, |sample, cx| {
                assert!(sample.numbers[index].read(cx).value() > before)
            });
            let current = retained(cx);
            assert_eq!(
                std::sync::Arc::ptr_eq(&previous, &current),
                index == 0,
                "range paint reuses paths; amplitude changes the actual envelope"
            );
            previous = current;
        }
        let before = view.read_with(cx, |sample, cx| sample.numbers[0].read(cx).value());
        view.update(cx, |sample, cx| sample.set_enabled(false, cx));
        visual.simulate_keystrokes("up");
        visual.run_until_parked();
        view.read_with(cx, |sample, cx| {
            assert_eq!(sample.numbers[0].read(cx).value(), before)
        });
        assert!(std::sync::Arc::ptr_eq(&previous, &retained(cx)));
        view.update(cx, |sample, cx| {
            sample.narrow = true;
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("sandbox-waveform").unwrap().size.width <= px(260.0));
        assert!(!std::sync::Arc::ptr_eq(&previous, &retained(cx)));
    }
}

#[gpui::test]
fn sandbox_right_drag_clears_skipped_bars_and_disable_survives_restyle(cx: &mut TestAppContext) {
    let item = Item {
        name: "bar editor",
        category: "graphics",
        demo: Demo::Bars,
    };
    let handle = cx.add_window(|_, cx| Sample::new(Sample::prepare(item, &*cx).unwrap(), cx));
    let view = handle.root(cx).unwrap();
    view.update(cx, |sample, cx| {
        sample.values = [0.8; 64];
        sample.bars.update(cx, |bars, cx| {
            bars.set_values(sample.values, 32, cx).unwrap()
        });
    });
    let mut visual = VisualTestContext::from_window(*handle, cx);
    visual.run_until_parked();
    let bounds = visual.debug_bounds("sandbox-bars").unwrap();
    let at = |index: f32| {
        point(
            bounds.left() + bounds.size.width * (index + 0.5) / 32.0,
            bounds.top() + px(2.0),
        )
    };
    visual.simulate_mouse_down(at(3.0), MouseButton::Right, Modifiers::default());
    view.read_with(cx, |s, _| assert_eq!(s.values[3], 0.0));
    visual.simulate_mouse_move(at(25.0), Some(MouseButton::Right), Modifiers::default());
    visual.simulate_mouse_up(at(25.0), MouseButton::Right, Modifiers::default());
    view.read_with(cx, |s, _| {
        assert!(s.values[3..=25].iter().all(|v| *v == 0.0));
        assert_eq!(s.values[2], 0.8);
        assert_eq!(s.values[26], 0.8);
    });
    visual.simulate_mouse_down(at(26.0), MouseButton::Right, Modifiers::default());
    visual.simulate_keystrokes("escape");
    view.read_with(cx, |s, _| assert_eq!(s.values[26], 0.8));
    view.update(cx, |s, cx| {
        s.set_enabled(false, cx);
        s.restyle(cx).unwrap();
    });
    visual.run_until_parked();
    visual.simulate_mouse_down(at(26.0), MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at(31.0), MouseButton::Right, Modifiers::default());
    view.read_with(cx, |s, _| {
        assert!(s.values[26..32].iter().all(|v| *v == 0.8))
    });
}

#[gpui::test]
fn inline_value_catalog_entry_has_no_dial(cx: &mut TestAppContext) {
    let item = super::super::catalog::inventory()
        .into_iter()
        .find(|i| i.name == "inline value")
        .unwrap();
    let prepared = Sample::prepare(item, &*cx).unwrap();
    let handle = cx.add_window(|_, cx| Sample::new(prepared, cx));
    let mut visual = VisualTestContext::from_window(*handle, cx);
    visual.run_until_parked();
    assert!(visual.debug_bounds("sandbox-number-0-value").is_some());
    assert!(
        visual.debug_bounds("sandbox-number-0-knob").is_none(),
        "inline value must not silently render the standard knob fallback"
    );
}

#[gpui::test]
fn graph_fixture_marquee_replaces_toggles_and_cancels_selection(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_response_graph_keys);
    let item = Item {
        name: "response graph",
        category: "graphics",
        demo: Demo::Graph,
    };
    let prepared = Sample::prepare(item, &*cx).unwrap();
    let handle = cx.add_window(|_, cx| Sample::new(prepared, cx));
    handle
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    let view = handle.root(cx).unwrap();
    let mut visual = VisualTestContext::from_window(*handle, cx);
    visual.run_until_parked();
    let plot = view.read_with(cx, |s, cx| s.graph.read(cx).plot_bounds().unwrap());
    let at = |x, y| {
        point(
            plot.left() + plot.size.width * x,
            plot.bottom() - plot.size.height * y,
        )
    };
    visual.simulate_click(at(0.25, 0.3), Modifiers::default());
    visual.simulate_click(at(0.8, 0.5), Modifiers::default());
    visual.run_until_parked();
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let toggle = Modifiers {
        shift: true,
        platform: true,
        ..Modifiers::default()
    };
    let selected = |visual: &mut VisualTestContext| {
        view.read_with(visual, |s, _| {
            s.response
                .model
                .nodes
                .iter()
                .filter(|n| n.selected)
                .map(|n| n.id)
                .collect::<Vec<_>>()
        })
    };
    visual.simulate_mouse_down(at(0.2, 0.15), MouseButton::Left, shift);
    visual.simulate_mouse_move(at(0.58, 0.82), Some(MouseButton::Left), shift);
    visual.simulate_mouse_up(at(0.58, 0.82), MouseButton::Left, shift);
    visual.run_until_parked();
    assert_eq!(selected(&mut visual), vec![1, 2]);
    visual.simulate_mouse_down(at(0.7, 0.35), MouseButton::Left, toggle);
    visual.simulate_mouse_move(at(0.9, 0.65), Some(MouseButton::Left), toggle);
    visual.simulate_mouse_up(at(0.9, 0.65), MouseButton::Left, toggle);
    visual.run_until_parked();
    assert_eq!(selected(&mut visual), vec![1, 2, 3]);
    visual.simulate_mouse_down(at(0.15, 0.15), MouseButton::Left, shift);
    visual.simulate_mouse_move(at(0.3, 0.4), Some(MouseButton::Left), shift);
    visual.run_until_parked();
    assert_eq!(selected(&mut visual), vec![2]);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_eq!(selected(&mut visual), vec![1, 2, 3]);
    visual.simulate_mouse_up(at(0.3, 0.4), MouseButton::Left, shift);
    visual.simulate_click(at(0.5, 0.7), Modifiers::default());
    visual.simulate_click(at(0.25, 0.3), shift);
    visual.run_until_parked();
    assert_eq!(selected(&mut visual), vec![1, 2]);
    visual.simulate_click(at(0.95, 0.1), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(selected(&mut visual), vec![4]);
    visual.simulate_mouse_down(at(0.2, 0.15), MouseButton::Left, shift);
    visual.simulate_mouse_move(at(0.58, 0.82), Some(MouseButton::Left), shift);
    visual.run_until_parked();
    assert_eq!(selected(&mut visual), vec![1, 2]);
    view.update(&mut visual, |s, cx| s.set_enabled(false, cx));
    visual.run_until_parked();
    assert_eq!(selected(&mut visual), vec![4]);
}

#[gpui::test]
fn graph_fixture_line_follows_pointer_edits_and_cancel(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_response_graph_keys);
    let item = Item {
        name: "response graph",
        category: "graphics",
        demo: Demo::Graph,
    };
    let prepared = Sample::prepare(item, &*cx).expect("valid fixture");
    let handle = cx.add_window(|_, cx| Sample::new(prepared, cx));
    handle
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    let view = handle.root(cx).expect("sample");
    let mut visual = VisualTestContext::from_window(*handle, cx);
    visual.run_until_parked();
    let plot = view.read_with(cx, |s, cx| s.graph.read(cx).plot_bounds().unwrap());
    let at = |x, y| {
        point(
            plot.left() + plot.size.width * x,
            plot.bottom() - plot.size.height * y,
        )
    };
    let before = view.read_with(cx, |s, _| s.response.model.primary.clone());
    visual.simulate_mouse_down(at(0.5, 0.7), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(at(0.65, 0.8), Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    view.read_with(cx, |s, _| {
        assert_ne!(s.response.model.primary, before);
        assert!(
            s.response
                .model
                .primary
                .contains(&s.response.model.nodes[0].position)
        );
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    view.read_with(cx, |s, _| assert_eq!(s.response.model.primary, before));
    visual.simulate_mouse_up(at(0.65, 0.8), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_down(at(0.3, 0.2), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(at(0.3, 0.2), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    view.read_with(cx, |s, _| {
        assert_eq!(s.response.model.nodes.len(), 2);
        assert!(
            s.response
                .model
                .primary
                .contains(&s.response.model.nodes[1].position)
        );
        assert!(s.status.starts_with("node 2"), "{}", s.status);
    });
    visual.simulate_click(at(0.3, 0.2), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("backspace");
    visual.run_until_parked();
    view.read_with(cx, |s, _| {
        assert_eq!(s.response.model.nodes.len(), 1, "{}", s.status);
        assert_eq!(s.response.model.primary, before);
    });
}

#[gpui::test]
fn graph_creation_drags_immediately_and_escape_removes_uncommitted_point(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_response_graph_keys);
    let prepared = Sample::prepare(
        Item {
            name: "response graph",
            category: "graphics",
            demo: Demo::Graph,
        },
        &*cx,
    )
    .unwrap();
    let handle = cx.add_window(|_, cx| Sample::new(prepared, cx));
    handle
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    let view = handle.root(cx).unwrap();
    let mut visual = VisualTestContext::from_window(*handle, cx);
    visual.run_until_parked();
    let plot = view.read_with(cx, |s, cx| s.graph.read(cx).plot_bounds().unwrap());
    let at = |x, y| {
        point(
            plot.left() + plot.size.width * x,
            plot.bottom() - plot.size.height * y,
        )
    };
    visual.simulate_mouse_down(at(0.25, 0.25), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_move(at(0.7, 0.8), Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    view.read_with(cx, |s, _| {
        let node = s
            .response
            .model
            .nodes
            .iter()
            .find(|node| node.id == 2)
            .unwrap();
        assert!((node.position[0] - 0.7).abs() < 1e-4 && (node.position[1] - 0.8).abs() < 1e-4);
        assert!(s.response.model.primary.contains(&node.position));
    });
    visual.simulate_mouse_up(at(0.7, 0.8), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let committed = view.read_with(cx, |s, _| {
        (
            s.response.model.nodes.clone(),
            s.response.model.primary.clone(),
        )
    });
    visual.simulate_mouse_down(at(0.15, 0.6), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(at(0.2, 0.65), Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(at(0.2, 0.65), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    view.read_with(cx, |s, _| {
        assert_eq!(s.response.model.nodes, committed.0);
        assert_eq!(s.response.model.primary, committed.1);
    });
    view.update(cx, |s, cx| s.set_enabled(false, cx));
    visual.run_until_parked();
    visual.simulate_click(at(0.9, 0.2), Modifiers::default());
    visual.run_until_parked();
    view.read_with(cx, |s, _| assert_eq!(s.response.model.nodes, committed.0));
}

#[gpui::test]
fn theme_rebuild_cancels_live_bar_stroke_and_preserves_committed_color(cx: &mut TestAppContext) {
    let original = theme::preferences_in(&*cx);
    let item = Item {
        name: "bar editor",
        category: "graphics",
        demo: Demo::Bars,
    };
    let prepared = Sample::prepare(item, &*cx).expect("valid fixture");
    let handle = cx.add_window(|_, cx| Sample::new(prepared, cx));
    let view = handle.root(cx).expect("sample");
    let mut visual = VisualTestContext::from_window(*handle, cx);
    visual.run_until_parked();
    let before = view.read_with(cx, |s, cx| (s.values, s.picker.read(cx).color()));
    let bars = visual.debug_bounds("sandbox-bars").expect("bar hit area");
    let start = point(bars.left() + px(20.0), bars.top() + px(12.0));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        start + point(px(35.0), px(24.0)),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    visual.run_until_parked();
    view.read_with(cx, |s, _| assert_ne!(s.values, before.0));
    cx.update(|cx| {
        theme::apply_preferences_in(
            cx,
            hex_preferences::ThemePreferences {
                background: hex_preferences::RgbColor::new(225, 229, 238),
                text: hex_preferences::RgbColor::new(24, 27, 34),
                primary: hex_preferences::RgbColor::new(145, 25, 45),
                secondary: hex_preferences::RgbColor::new(16, 70, 145),
                ..hex_preferences::ThemePreferences::default()
            },
        );
    });
    view.update(cx, |s, cx| s.restyle(cx).expect("restyle"));
    visual.run_until_parked();
    view.read_with(cx, |s, cx| {
        assert_eq!(s.values, before.0);
        assert_eq!(s.picker.read(cx).color(), before.1);
    });
    visual.simulate_mouse_up(start, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    view.read_with(cx, |s, _| assert_eq!(s.values, before.0));
    cx.update(|cx| theme::apply_preferences_in(cx, original));
}
