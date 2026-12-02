//! Headless GPUI boundary tests for `Workspace` primitives and compositions.
use super::*;
use gpui::{Modifiers, TestAppContext, VisualTestContext, point};
struct OffsetRoot(Entity<Workspace>, bool);
impl Render for OffsetRoot {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(div().h(px(70.0)).flex_shrink_0())
            .child(
                div()
                    .id("workspace-test-parent")
                    .debug_selector(|| "workspace-test-parent".into())
                    .ml(px(160.0))
                    .w(px(220.0))
                    .h(px(if self.1 { 40.0 } else { 260.0 }))
                    .overflow_hidden()
                    .child(self.0.clone()),
            )
    }
}
fn fixture(cx: &mut TestAppContext, kind: Kind) -> (VisualTestContext, Entity<Workspace>) {
    cx.update(bind_numeric_control_keys);
    cx.update(bind_text_input_keys);
    let prepared = Workspace::prepare(kind).unwrap();
    let handle = cx.add_window(|window, cx| {
        window.activate_window();
        let entity = cx.new(|cx| Workspace::new(prepared, cx));
        entity.update(cx, |s, cx| s.focus_first(window, cx));
        OffsetRoot(entity, matches!(kind, Kind::Menu(_)))
    });
    let entity = handle.read_with(cx, |root, _| root.0.clone()).unwrap();
    let visual = VisualTestContext::from_window(*handle, cx);
    visual.run_until_parked();
    (visual, entity)
}
#[gpui::test]
fn shared_time_marker_fixture_uses_full_normalized_extent(cx: &mut TestAppContext) {
    let (mut visual, view) = fixture(cx, Kind::TimeMarkers);
    let preview = visual
        .debug_bounds("workspace-time-marker-preview")
        .unwrap();
    let first = visual.debug_bounds("sandbox-marker-Top-start").unwrap();
    let last = visual.debug_bounds("sandbox-marker-Top-end").unwrap();
    assert!((f32::from(first.right() - preview.left() - preview.size.width * 0.25)).abs() < 1.0);
    assert!((f32::from(last.left() - preview.left() - preview.size.width * 0.5)).abs() < 1.0);
    view.update(&mut visual, |view, cx| {
        view.numbers[0].update(cx, |number, cx| number.set_external_value(1.0, cx).unwrap());
        view.numbers[1].update(cx, |number, cx| number.set_external_value(0.0, cx).unwrap());
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(
        visual
            .debug_bounds("sandbox-marker-Top-start")
            .unwrap()
            .right(),
        preview.left()
    );
    assert_eq!(
        visual
            .debug_bounds("sandbox-marker-Top-end")
            .unwrap()
            .left(),
        preview.right()
    );
}
#[gpui::test]
fn glyph_toggles_keep_small_corners_and_show_hover_feedback(cx: &mut TestAppContext) {
    struct Restore(hex_preferences::ThemePreferences);
    impl Drop for Restore {
        fn drop(&mut self) {
            theme::apply_preferences(self.0);
        }
    }
    let _restore = Restore(theme::preferences());
    for palette in [
        hex_preferences::ThemePreferences::default(),
        hex_preferences::ThemePreferences {
            background: hex_preferences::RgbColor::new(225, 229, 238),
            text: hex_preferences::RgbColor::new(24, 27, 34),
            primary: hex_preferences::RgbColor::new(145, 25, 45),
            secondary: hex_preferences::RgbColor::new(16, 70, 145),
        },
    ] {
        theme::apply_preferences(palette);
        for name in [
            "play", "stop", "record", "arm", "mute", "solo", "track", "fold",
        ] {
            let (mut visual, view) = fixture(cx, Kind::Button(name));
            let bounds = visual.debug_bounds("workspace-button").unwrap();
            let scale = visual.update(|window, _| window.scale_factor());
            assert_eq!(
                visual
                    .rendered_surface_geometry("workspace-button")
                    .unwrap()
                    .0
                    .top_left,
                px(TOGGLE_CORNER_RADIUS).scale(scale),
                "idle {name}"
            );
            visual.simulate_click(bounds.center(), Modifiers::default());
            visual.simulate_mouse_move(point(px(10.0), px(10.0)), None, Modifiers::default());
            visual.run_until_parked();
            let active = visual.rendered_background("workspace-button");
            assert_eq!(active, Some(rgb(theme::control_style().accent).into()));
            visual.simulate_mouse_move(bounds.center(), None, Modifiers::default());
            visual.run_until_parked();
            assert_ne!(
                visual.rendered_background("workspace-button"),
                active,
                "hover {name}"
            );
            visual.simulate_mouse_move(point(px(10.0), px(10.0)), None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(
                visual.rendered_background("workspace-button"),
                active,
                "leave {name}"
            );
            assert_eq!(
                visual
                    .rendered_surface_geometry("workspace-button")
                    .unwrap()
                    .0
                    .top_left,
                px(TOGGLE_CORNER_RADIUS).scale(scale),
                "active {name}"
            );
            view.read_with(&visual, |s, _| assert!(s.active));
        }
    }
}
#[gpui::test]
fn actual_popup_composition_is_foreground_at_window_coordinates(cx: &mut TestAppContext) {
    for grid in [false, true] {
        let (mut visual, view) = fixture(cx, Kind::Menu(grid));
        let button = visual.debug_bounds("workspace-open-menu").unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        let panel = visual.debug_bounds("context-menu-panel").unwrap();
        assert!(
            (panel.left() - button.center().x).abs() < px(1.0),
            "window position must not include the fixture offset twice"
        );
        let choice = visual
            .debug_bounds(if grid {
                "context-menu-choice-3"
            } else {
                "context-menu-item"
            })
            .unwrap();
        assert!(
            choice.center().y
                > visual
                    .debug_bounds("workspace-test-parent")
                    .unwrap()
                    .bottom()
        );
        visual.simulate_click(choice.center(), Modifiers::default());
        visual.run_until_parked();
        view.read_with(&visual, |s, _| {
            assert!(s.menu.is_none());
            assert_eq!(s.count, if grid { 3 } else { 2 });
        });
        visual.simulate_keystrokes("enter down enter");
        visual.run_until_parked();
        view.read_with(&visual, |s, _| {
            assert!(s.menu.is_none());
            assert_eq!(s.count, 1);
        });
        view.update(&mut visual, |s, cx| s.set_enabled(false, cx));
        visual.run_until_parked();
        visual.simulate_click(button.center(), Modifiers::default());
        view.read_with(&visual, |s, _| assert!(s.menu.is_none()));
    }
}
#[gpui::test]
fn text_buttons_and_scrolling_rows_have_real_local_input(cx: &mut TestAppContext) {
    for kind in [TextInputKind::Value, TextInputKind::Search] {
        let (mut visual, view) = fixture(cx, Kind::Text(kind));
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("MiXeD 🎹");
        visual.run_until_parked();
        view.read_with(&visual, |s, cx| {
            assert_eq!(
                s.text.read(cx).text(),
                if kind == TextInputKind::Value {
                    "MiXeD 🎹"
                } else {
                    "mixed 🎹"
                }
            )
        });
        view.update(&mut visual, |s, cx| s.set_enabled(false, cx));
        visual.run_until_parked();
        visual.simulate_input("ignored");
        view.read_with(&visual, |s, cx| {
            assert!(!s.text.read(cx).text().contains("ignored"))
        });
    }
    let (mut visual, view) = fixture(cx, Kind::Button("play"));
    let button = visual.debug_bounds("workspace-button").unwrap();
    assert_eq!(button.size.width, px(20.0));
    assert_eq!(button.size.height, px(20.0));
    // A click must restore this control's keyboard target after toolbar focus.
    visual.update(|window, _| window.blur());
    visual.simulate_click(button.center(), Modifiers::default());
    visual.update(|window, cx| view.read_with(cx, |s, _| assert!(s.focus.is_focused(window))));
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    view.read_with(&visual, |s, _| {
        assert_eq!(s.count, 2);
        assert!(!s.active);
    });
    view.update(&mut visual, |s, cx| s.set_enabled(false, cx));
    visual.run_until_parked();
    visual.simulate_click(button.center(), Modifiers::default());
    view.read_with(&visual, |s, _| assert_eq!(s.count, 2));
    let (mut visual, view) = fixture(cx, Kind::ScrollingList);
    let list = visual.debug_bounds("workspace-scroll-list").unwrap();
    let before = visual.debug_bounds("workspace-row-0").unwrap();
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: list.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(-200.0))),
        touch_phase: gpui::TouchPhase::Moved,
        ..Default::default()
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("workspace-row-0").unwrap().top() < before.top());
    let row = visual.debug_bounds("workspace-row-10").unwrap();
    assert!(list.contains(&row.center()));
    let scale = visual.update(|window, _| window.scale_factor());
    let geometry = visual
        .rendered_surface_geometry("workspace-row-10")
        .unwrap();
    assert_eq!(geometry.0.top_left, px(TOGGLE_CORNER_RADIUS).scale(scale));
    visual.simulate_click(row.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual.rendered_surface_geometry("workspace-row-10"),
        Some(geometry)
    );
    view.read_with(&visual, |s, _| assert!(s.status.contains("row · 11")));
    visual.simulate_keystrokes("down");
    visual.run_until_parked();
    view.read_with(&visual, |s, _| assert_eq!(s.count, 11));
}
#[gpui::test]
fn meter_fixtures_use_one_signal_warning_and_overload_palette(cx: &mut TestAppContext) {
    for kind in [
        Kind::LevelMeter,
        Kind::OutputMeter,
        Kind::MeterIndicator(MeterChannels::Mono),
        Kind::MeterIndicator(MeterChannels::Stereo),
    ] {
        let (mut visual, view) = fixture(cx, kind);
        let fill = match kind {
            Kind::LevelMeter => "workspace-gauge-0-fill",
            Kind::OutputMeter => "output-meter-left-fill",
            _ => "workspace-indicator-channel-0-fill",
        };
        let calibrated = matches!(kind, Kind::MeterIndicator(_));
        for (amplitude, dbfs, overload, color) in [
            (
                0.1,
                -30.0,
                false,
                theme::color(theme::PaletteRole::Secondary),
            ),
            (
                0.95,
                -0.44,
                false,
                theme::color(theme::PaletteRole::Primary),
            ),
            (1.1, 1.0, true, 0xe34b4b),
        ] {
            view.update(&mut visual.cx, |view, cx| {
                view.numbers[0].update(cx, |n, cx| {
                    n.set_external_value(if calibrated { dbfs } else { amplitude }, cx)
                        .unwrap()
                });
                view.selector.update(cx, |s, cx| {
                    s.set_selected(if calibrated && overload { 3 } else { 0 }, cx)
                        .unwrap()
                });
                cx.notify();
            });
            visual.run_until_parked();
            assert_eq!(
                visual.rendered_background(fill),
                Some(rgb(color).into()),
                "{kind:?}"
            );
        }
    }
}

#[gpui::test]
fn both_meter_fixtures_follow_local_levels_and_unavailable_choices(cx: &mut TestAppContext) {
    for kind in [Kind::LevelMeter, Kind::OutputMeter] {
        let (mut visual, view) = fixture(cx, kind);
        let fill = if kind == Kind::LevelMeter {
            "workspace-gauge-0-fill"
        } else {
            "output-meter-left-fill"
        };
        let before = visual.debug_bounds(fill).unwrap();
        visual.simulate_keystrokes("up up up up up up up up");
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(fill).unwrap().size.height > before.size.height,
            "{kind:?}"
        );
        let choice = visual.debug_bounds("workspace-meter-state").unwrap();
        visual.simulate_click(choice.center(), Modifiers::default());
        visual.run_until_parked();
        let invalid = visual
            .debug_bounds("workspace-meter-state-option-4")
            .unwrap();
        visual.simulate_click(invalid.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(visual.debug_bounds(fill).unwrap().size.height, px(0.0));
        view.read_with(&visual, |s, cx| {
            assert!(matches!(s.signal(cx),MeterInput::Last {left,..} if left.is_nan()))
        });
    }
}
#[gpui::test]
fn round_actions_are_one_shot_for_pointer_keyboard_and_accessibility(cx: &mut TestAppContext) {
    for kind in [RoundActionKind::Label, RoundActionKind::Icon] {
        let (mut visual, view) = fixture(cx, Kind::RoundAction(kind));
        let button = visual.debug_bounds("workspace-round-action").unwrap();
        assert_eq!(button.size.height, px(ROUND_ACTION_SIZE));
        assert_eq!(
            button.size.width,
            px(if kind == RoundActionKind::Label {
                40.0
            } else {
                ROUND_ACTION_SIZE
            })
        );
        visual.simulate_mouse_move(point(px(500.0), px(400.0)), None, Modifiers::default());
        visual.run_until_parked();
        let idle = visual.rendered_background("workspace-round-action");
        visual.simulate_mouse_down(
            button.center(),
            gpui::MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        view.read_with(&visual, |view, _| assert_eq!(view.count, 0));
        visual.simulate_mouse_up(
            button.center(),
            gpui::MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_move(point(px(500.0), px(400.0)), None, Modifiers::default());
        visual.run_until_parked();
        view.read_with(&visual, |view, _| {
            assert_eq!(view.count, 1);
            assert!(!view.active);
        });
        assert_eq!(visual.rendered_background("workspace-round-action"), idle);
        visual.simulate_keystrokes("space enter");
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
            is_held: true,
        });
        visual.run_until_parked();
        view.read_with(&visual, |view, _| {
            assert_eq!(view.count, 3);
            assert!(!view.active);
        });
        let id = visual.update(|window, _| {
            let node = window
                .accessibility_nodes()
                .find(|node| {
                    node.descriptor.name.as_ref()
                        == if kind == RoundActionKind::Label {
                            "run local labeled action"
                        } else {
                            "run local icon action"
                        }
                })
                .unwrap();
            assert_eq!(node.descriptor.value, gpui::AccessibilityValue::Button);
            node.descriptor.id
        });
        assert!(
            visual.update(|window, cx| window.perform_accessibility_action(
                id,
                &gpui::AccessibilityAction::Press,
                cx
            ))
        );
        visual.run_until_parked();
        view.read_with(&visual, |view, _| {
            assert_eq!(view.count, 4);
            assert!(!view.active);
        });
        assert_eq!(visual.rendered_background("workspace-round-action"), idle);
        view.update(&mut visual, |view, cx| view.set_enabled(false, cx));
        visual.run_until_parked();
        visual.simulate_click(button.center(), Modifiers::default());
        visual.simulate_keystrokes("space enter");
        assert!(
            !visual.update(|window, cx| window.perform_accessibility_action(
                id,
                &gpui::AccessibilityAction::Press,
                cx
            ))
        );
        view.read_with(&visual, |view, _| {
            assert_eq!(view.count, 4);
            assert!(!view.active);
        });
    }
}
#[gpui::test]
fn shared_splitter_sandbox_axes_keep_release_cancel_focus_theme_and_disabled_policy(
    cx: &mut TestAppContext,
) {
    struct Restore(hex_preferences::ThemePreferences);
    impl Drop for Restore {
        fn drop(&mut self) {
            theme::apply_preferences(self.0);
        }
    }
    let _restore = Restore(theme::preferences());
    for palette in [
        hex_preferences::ThemePreferences::default(),
        hex_preferences::ThemePreferences {
            background: hex_preferences::RgbColor::new(225, 229, 238),
            text: hex_preferences::RgbColor::new(24, 27, 34),
            primary: hex_preferences::RgbColor::new(145, 25, 45),
            secondary: hex_preferences::RgbColor::new(16, 70, 145),
        },
    ] {
        theme::apply_preferences(palette);
        for axis in [SplitterAxis::Horizontal, SplitterAxis::Vertical] {
            let (mut visual, view) = fixture(cx, Kind::Splitter(axis));
            visual.simulate_resize(gpui::size(px(420.0), px(420.0)));
            let along = |origin: gpui::Point<gpui::Pixels>, delta| match axis {
                SplitterAxis::Horizontal => origin + point(px(delta), px(0.0)),
                SplitterAxis::Vertical => origin + point(px(0.0), px(delta)),
            };
            let extent = |visual: &mut VisualTestContext| {
                let pane = visual.debug_bounds("workspace-splitter-first").unwrap();
                if axis == SplitterAxis::Horizontal {
                    pane.size.width
                } else {
                    pane.size.height
                }
            };
            assert_eq!(extent(&mut visual), px(80.0));
            assert_eq!(
                visual.rendered_background("workspace-splitter"),
                Some(rgb(theme::control_style().border).into())
            );
            let start = visual.debug_bounds("workspace-splitter").unwrap().center();
            visual.simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(
                along(start, 28.0),
                gpui::MouseButton::Left,
                Modifiers::default(),
            );
            assert_eq!(extent(&mut visual), px(108.0));
            visual.simulate_mouse_up(
                along(start, 44.0),
                gpui::MouseButton::Left,
                Modifiers::default(),
            );
            assert_eq!(extent(&mut visual), px(124.0));
            for _ in 0..3 {
                visual.run_until_parked();
            }
            view.read_with(&visual, |v, _| {
                assert_eq!(v.count, 1);
                assert!(v.splitter.is_none());
            });
            let start = visual.debug_bounds("workspace-splitter").unwrap().center();
            visual.simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(
                along(start, -20.0),
                gpui::MouseButton::Left,
                Modifiers::default(),
            );
            assert_eq!(extent(&mut visual), px(104.0));
            view.read_with(&visual, |v, _| assert!(v.splitter.is_some()));
            visual.simulate_keystrokes("escape");
            visual.simulate_mouse_up(
                along(start, -40.0),
                gpui::MouseButton::Left,
                Modifiers::default(),
            );
            assert_eq!(extent(&mut visual), px(124.0));
            let start = visual.debug_bounds("workspace-splitter").unwrap().center();
            visual.simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(
                along(start, -20.0),
                gpui::MouseButton::Left,
                Modifiers::default(),
            );
            assert_eq!(extent(&mut visual), px(104.0));
            view.read_with(&visual, |v, _| assert!(v.splitter.is_some()));
            view.update(&mut visual, |v, cx| v.set_enabled(false, cx));
            visual.simulate_mouse_up(
                along(start, -40.0),
                gpui::MouseButton::Left,
                Modifiers::default(),
            );
            let start = visual.debug_bounds("workspace-splitter").unwrap().center();
            visual.simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(
                along(start, 44.0),
                gpui::MouseButton::Left,
                Modifiers::default(),
            );
            assert_eq!(extent(&mut visual), px(124.0));
            view.update(&mut visual, |v, cx| v.set_enabled(true, cx));
            let start = visual.debug_bounds("workspace-splitter").unwrap().center();
            visual.simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(
                along(start, -20.0),
                gpui::MouseButton::Left,
                Modifiers::default(),
            );
            assert_eq!(extent(&mut visual), px(104.0));
            view.read_with(&visual, |v, _| assert!(v.splitter.is_some()));
            visual.update(|window, _| window.blur());
            visual.run_until_parked();
            assert_eq!(extent(&mut visual), px(124.0));
            view.read_with(&visual, |v, _| {
                assert_eq!(v.count, 1);
                assert!(v.splitter.is_none());
            });
        }
    }
}

#[gpui::test]
fn calibrated_meter_fixtures_show_local_dbfs_peaks_and_explicit_states(cx: &mut TestAppContext) {
    for channels in [MeterChannels::Mono, MeterChannels::Stereo] {
        let (mut visual, view) = fixture(cx, Kind::MeterIndicator(channels));
        let first_fill = visual
            .debug_bounds("workspace-indicator-channel-0-fill")
            .unwrap();
        let first_peak = visual
            .debug_bounds("workspace-indicator-channel-0-peak")
            .unwrap();
        assert!(first_fill.size.height > px(0.0));
        assert_eq!(
            visual
                .debug_bounds("workspace-indicator-channel-1")
                .is_some(),
            channels == MeterChannels::Stereo
        );
        visual.simulate_keystrokes("up up");
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds("workspace-indicator-channel-0-fill")
                .unwrap()
                .size
                .height
                > first_fill.size.height
        );
        visual.update(|window, cx| {
            view.read_with(cx, |view, cx| {
                view.numbers[1].focus_handle(cx).focus(window)
            })
        });
        visual.simulate_keystrokes("up up");
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds("workspace-indicator-channel-0-peak")
                .unwrap()
                .top()
                < first_peak.top()
        );
        for selected in [1, 2, 3, 0] {
            let selector = visual.debug_bounds("workspace-meter-state").unwrap();
            visual.simulate_click(selector.center(), Modifiers::default());
            visual.run_until_parked();
            let option = visual
                .debug_bounds(match selected {
                    1 => "workspace-meter-state-option-1",
                    2 => "workspace-meter-state-option-2",
                    3 => "workspace-meter-state-option-3",
                    _ => "workspace-meter-state-option-0",
                })
                .unwrap();
            visual.simulate_click(option.center(), Modifiers::default());
            visual.run_until_parked();
            let fill = visual
                .debug_bounds("workspace-indicator-channel-0-fill")
                .unwrap();
            if matches!(selected, 1 | 2) {
                assert_eq!(fill.size.height, px(0.0));
                assert!(
                    visual
                        .debug_bounds("workspace-indicator-channel-0-peak")
                        .is_none()
                );
            } else {
                assert!(fill.size.height > px(0.0));
                assert!(
                    visual
                        .debug_bounds("workspace-indicator-channel-0-peak")
                        .is_some()
                );
            }
            assert_eq!(
                visual
                    .debug_bounds("workspace-indicator-channel-0-above")
                    .is_some(),
                selected == 3
            );
            if selected == 3 {
                let cap = visual
                    .debug_bounds("workspace-indicator-channel-0-above")
                    .unwrap();
                visual.simulate_click(cap.center(), Modifiers::default());
                visual.run_until_parked();
                assert!(
                    visual
                        .debug_bounds("workspace-indicator-channel-0-above")
                        .is_none()
                );
            }
        }
    }
}
