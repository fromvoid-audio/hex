//! Pointer resize and painted compact-heading contract; no native GPU claim.
use super::*;
use crate::theme;

fn picker(
    cx: &mut TestAppContext,
) -> (
    gpui::AnyWindowHandle,
    gpui::Entity<EditorView>,
    PreferencesTestDirectory,
) {
    cx.update(crate::editor::bind_editor_keys);
    let directory = PreferencesTestDirectory::new();
    let samples = directory.0.join("samples");
    std::fs::create_dir_all(&samples).unwrap();
    let handle = *cx.add_window(|_, _| Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_browser_directory(
                    window,
                    cx,
                    Service::new(48_000, 16, 8_000_000).unwrap(),
                    &directory.0,
                )
            })
        })
        .unwrap();
    editor.read_with(cx, |view, _| {
        assert_eq!(view.browser.directory, samples);
        assert_eq!(view.browser.places, vec![samples.clone()]);
        assert_eq!(view.sample_roots(), vec![samples]);
    });
    (handle, editor, directory)
}

#[gpui::test]
fn browser_picker_compact_rows_share_blue_selection_and_readable_ink(cx: &mut TestAppContext) {
    #[cfg(target_os = "macos")]
    {
        cx.use_native_text_system()
            .expect("native bundled-font shaping");
        cx.update(|cx| theme::load_fonts(cx).expect("bundled ioskeley mono"));
    }
    let (handle, editor, _directory) = picker(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let rows = [
        "browser-section-all",
        "browser-section-samples",
        "browser-section-devices",
        "browser-section-projects",
        "browser-section-vst3",
        "browser-place-0",
        "browser-collection-0",
        "browser-collection-1",
        "browser-collection-2",
    ];
    let hover = theme::color_in(&*visual, theme::PaletteRole::Hover);
    let fill = theme::color_in(&*visual, theme::PaletteRole::Secondary);
    let ink = theme::readable_text(
        fill,
        theme::color_in(&*visual, theme::PaletteRole::Background),
    );
    for width in [124.0, 23.0] {
        resize(visual, width);
        for row in rows {
            assert_eq!(visual.debug_bounds(row).unwrap().size.height, px(18.0));
        }
        for (row, label, glyph) in [
            (
                "browser-section-devices",
                "browser-picker-label-section-1",
                Some("browser-picker-glyph-section-1"),
            ),
            (
                "browser-place-0",
                "browser-picker-label-place-0",
                Some("browser-picker-glyph-place-0"),
            ),
            (
                "browser-collection-1",
                "browser-picker-label-collection-1",
                None,
            ),
        ] {
            let bounds = visual.debug_bounds(row).unwrap();
            visual.simulate_mouse_move(bounds.center(), None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(
                visual.rendered_background(row),
                Some(gpui::Background::from(gpui::rgb(hover))),
                "{row} at {width} px should hover like browser results"
            );
            visual.simulate_click(bounds.center(), Modifiers::default());
            visual.run_until_parked();
            assert_eq!(
                visual.rendered_background(row),
                Some(gpui::Background::from(gpui::rgb(fill)))
            );
            if width > 23.0 {
                let label_bounds = visual.debug_bounds(label).unwrap();
                assert!(
                    label_bounds.left() >= bounds.left() && label_bounds.right() <= bounds.right()
                );
                #[cfg(target_os = "macos")]
                assert!(
                    visual
                        .rendered_monochrome_colors(label)
                        .contains(&gpui::rgb(ink).into()),
                    "selected label ink: {label}; expected={ink:x}; actual={:?}",
                    visual.rendered_monochrome_colors(label)
                );
            }
            if let Some(glyph) = glyph {
                assert!(
                    visual
                        .rendered_monochrome_colors(glyph)
                        .contains(&gpui::rgb(ink).into()),
                    "selected glyph ink: {glyph}"
                );
                let icon = visual.debug_bounds(glyph).unwrap();
                assert!((f32::from(icon.center().y - bounds.center().y)).abs() <= 0.5);
                assert!(icon.top() >= bounds.top() && icon.bottom() <= bounds.bottom());
            }
            let focus = editor.read_with(visual, |view, _| view.browser.results_focus.clone());
            assert!(visual.update(|window, _| focus.is_focused(window)));
        }
    }
}

#[gpui::test]
fn browser_picker_near_minimum_resize_captures_and_retains_exact_control_minimum(
    cx: &mut TestAppContext,
) {
    let (handle, _editor, _directory) = picker(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let minimum = f32::from(visual.debug_bounds("browser-control-⚙").unwrap().size.width) + 1.0;
    let divider = visual.debug_bounds("browser-sidebar-resize").unwrap();
    let before = visual.debug_bounds("browser-sidebar").unwrap();
    let near = minimum + f32::from(divider.size.width) * 0.5;
    let target = divider.center() + point(px(near) - before.size.width, px(0.0));
    visual.simulate_mouse_down(divider.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("browser-sidebar").unwrap().size.width,
        px(minimum),
        "near-minimum drag must capture the exact existing minimum and stay there after release"
    );
}

fn resize(visual: &mut VisualTestContext, width: f32) {
    let before = visual.debug_bounds("browser-sidebar").unwrap();
    let divider = visual.debug_bounds("browser-sidebar-resize").unwrap();
    let target = divider.center() + point(px(width) - before.size.width, px(0.0));
    visual.simulate_mouse_down(divider.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
}
fn selector(prefix: &str, name: &str) -> &'static str {
    Box::leak(format!("browser-picker-heading-{prefix}{name}").into_boxed_str())
}

#[gpui::test]
fn browser_picker_compact_heading_paint_retains_every_source_row_and_settings_slot(
    cx: &mut TestAppContext,
) {
    let (handle, editor, directory) = picker(cx);
    let long_place = directory
        .0
        .join("samples")
        .join("a very long custom place name for clipping");
    std::fs::create_dir(&long_place).unwrap();
    editor.update(cx, |view, cx| {
        view.browser.places[0] = long_place.clone();
        cx.notify();
    });
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let rows = [
        "browser-collection-0",
        "browser-collection-1",
        "browser-collection-2",
        "browser-section-samples",
        "browser-section-devices",
        "browser-section-projects",
        "browser-section-all",
        "browser-section-vst3",
        "browser-control-⚙",
        "browser-place-0",
    ];
    let glyphs = [
        "browser-picker-glyph-collection-0",
        "browser-picker-glyph-collection-1",
        "browser-picker-glyph-collection-2",
        "browser-picker-glyph-section-0",
        "browser-picker-glyph-section-1",
        "browser-picker-glyph-section-2",
        "browser-picker-glyph-section-3",
        "browser-picker-glyph-section-4",
        "browser-picker-glyph-place-0",
    ];
    let outer = visual.debug_bounds("browser-resize-handle").unwrap();
    for settings in [false, true] {
        resize(visual, 124.0);
        if settings {
            let gear = visual.debug_bounds("browser-control-⚙").unwrap();
            visual.simulate_click(gear.center(), Modifiers::default());
            visual.run_until_parked();
        }
        let before_rows = rows.map(|name| visual.debug_bounds(name).unwrap());
        let before_glyphs = glyphs.map(|name| visual.debug_bounds(name).unwrap());
        let names = if settings {
            vec!["collections", "library", "sections", "places"]
        } else {
            vec!["collections", "library", "places"]
        };
        let headings = names
            .iter()
            .map(|name| (*name, visual.debug_bounds(selector("", name)).unwrap()))
            .collect::<Vec<_>>();
        for (requested, expected) in [
            (124.0, 124.0),
            (80.0, 80.0),
            (36.0, 36.0),
            (25.0, 23.0),
            (28.0, 23.0),
            (35.0, 35.0),
            (23.0, 23.0),
            (124.0, 124.0),
        ] {
            resize(visual, requested);
            assert_eq!(
                visual.debug_bounds("browser-sidebar").unwrap().size.width,
                px(expected)
            );
            assert_eq!(visual.debug_bounds("browser-resize-handle").unwrap(), outer);
            for (name, before) in rows.into_iter().zip(before_rows) {
                let after = visual.debug_bounds(name).unwrap();
                assert_eq!(after.origin, before.origin, "row {name} at {requested}");
                assert_eq!(
                    after.size.height, before.size.height,
                    "row {name} at {requested}"
                );
            }
            for (name, before) in glyphs.into_iter().zip(before_glyphs) {
                assert_eq!(
                    visual.debug_bounds(name).unwrap(),
                    before,
                    "glyph {name} at {requested}"
                );
            }
            for (name, before) in &headings {
                let after = visual.debug_bounds(selector("", name)).unwrap();
                assert_eq!(after.origin, before.origin);
                assert_eq!(after.size.height, before.size.height);
                let text = visual.debug_bounds(selector("text-", name));
                let mark = visual.debug_bounds(selector("mark-", name));
                if expected == 23.0 {
                    assert!(
                        text.is_none(),
                        "hidden heading descendants must not reach paint: {name}"
                    );
                    let mark = mark.expect("compact separator paints");
                    assert_eq!(
                        mark.center().x,
                        visual.debug_bounds("browser-control-⚙").unwrap().center().x
                    );
                    assert_eq!(mark.size.height, px(1.0));
                    assert!(mark.origin.y >= after.origin.y && mark.bottom() <= after.bottom());
                    assert!(
                        visual
                            .rendered_background(selector("mark-", name))
                            .is_some(),
                        "actual separator scene quad"
                    );
                } else {
                    assert!(text.is_some(), "expanded heading text paints: {name}");
                    assert!(mark.is_none());
                }
            }
            if expected == 23.0 {
                assert_eq!(
                    visual
                        .debug_bounds("browser-picker-label-place-0")
                        .unwrap()
                        .size
                        .width,
                    px(0.0)
                );
            }
        }
    }
    editor.read_with(visual, |view, _| {
        assert_eq!(view.browser.places[0], long_place);
        assert!(view.pending_requests.is_empty());
        assert!(view.audio_pub.pending_audio_commands.is_empty());
    });
}

#[gpui::test]
fn browser_picker_compact_drag_hysteresis_avoids_chatter_and_keeps_other_widths_continuous(
    cx: &mut TestAppContext,
) {
    let (handle, _editor, _directory) = picker(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let sidebar = visual.debug_bounds("browser-sidebar").unwrap();
    let divider = visual.debug_bounds("browser-sidebar-resize").unwrap();
    let start = divider.center();
    let minimum = f32::from(visual.debug_bounds("browser-control-⚙").unwrap().size.width) + 1.0;
    let band = f32::from(divider.size.width);
    let cases = [
        (minimum + band + 1.0, minimum + band + 1.0),
        (minimum + band * 0.5, minimum),
        (minimum + band + 1.0, minimum),
        (minimum + 2.0 * band, minimum),
        (minimum + 2.0 * band + 1.0, minimum + 2.0 * band + 1.0),
        (minimum + band + 1.0, minimum + band + 1.0),
        (minimum + band, minimum),
        (minimum + band + 0.5, minimum),
        (minimum - 10.0, minimum),
        (80.5, 80.5),
        (79.25, 79.25),
    ];
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    for (raw, expected) in cases {
        let target = start + point(px(raw) - sidebar.size.width, px(0.0));
        visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let painted = visual.debug_bounds("browser-sidebar").unwrap().size.width;
        if expected.fract() == 0.0 {
            assert_eq!(painted, px(expected), "raw width {raw}");
        } else {
            // GPUI rounds fractional line/box origins to the device-pixel grid.
            // Capture remains exact; ordinary widths retain only this paint rounding.
            assert!(
                f32::from(painted - px(expected)).abs() <= 0.5,
                "raw width {raw}: {painted:?}"
            );
        }
    }
    let target = start + point(px(minimum + band * 0.5) - sidebar.size.width, px(0.0));
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("browser-sidebar").unwrap().size.width,
        px(minimum)
    );
    for _ in 0..3 {
        resize(visual, minimum + band);
        assert_eq!(
            visual.debug_bounds("browser-sidebar").unwrap().size.width,
            px(minimum)
        );
        resize(visual, 90.0);
        assert_eq!(
            visual.debug_bounds("browser-sidebar").unwrap().size.width,
            px(90.0)
        );
        resize(visual, minimum + band * 0.5);
    }
}

#[gpui::test]
fn help_toggle_preserves_collapsed_source_identification_query_focus_and_changelog(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _directory) = picker(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let minimum = f32::from(visual.debug_bounds("browser-control-⚙").unwrap().size.width) + 1.0;
    resize(visual, minimum);
    let deadline = crate::test_wait::hang_deadline();
    while editor.read_with(visual, |view, _| view.state.is_none()) {
        editor.update(visual, |view, cx| {
            view.tick(cx);
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            std::time::Instant::now() < deadline,
            "initial worker snapshot"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let revision = editor.read_with(visual, |view, _| {
        view.state
            .as_ref()
            .map(|state| (state.revision, state.can_undo, state.can_redo))
    });
    let query = visual.debug_bounds("browser-search").unwrap().center();
    visual.simulate_click(query, Modifiers::default());
    for (index, enabled) in [false, true, false].into_iter().enumerate() {
        assert_eq!(visual.update(|_, cx| crate::tooltips::enabled(cx)), enabled);
        editor.update_in(visual, |view, window, cx| {
            assert!(
                view.browser
                    .search
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
        });
        for target in [
            "browser-section-samples",
            "browser-section-devices",
            "browser-section-projects",
            "browser-section-all",
            "browser-section-vst3",
            "browser-place-0",
        ] {
            let center = visual.debug_bounds(target).unwrap().center();
            visual.simulate_mouse_move(center, None, Modifiers::default());
            visual.run_until_parked();
            visual
                .executor()
                .advance_clock(std::time::Duration::from_secs(1));
            visual.run_until_parked();
            assert!(
                visual.debug_bounds("identification-tooltip").is_some(),
                "{target}, enabled={enabled}"
            );
        }
        assert_eq!(
            editor.read_with(visual, |view, _| view.state.as_ref().map(|state| (
                state.revision,
                state.can_undo,
                state.can_redo
            ))),
            revision
        );
        if index < 2 {
            let button = visual.debug_bounds("help-tooltip-toggle").unwrap().center();
            visual.simulate_click(button, Modifiers::default());
            visual.run_until_parked();
        }
    }
    let changelog = visual.debug_bounds("open-changelog").unwrap().center();
    visual.simulate_click(changelog, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("changelog-notes").is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("changelog-notes").is_none());
    let node = visual.update(|window, _| {
        window
            .accessibility_nodes()
            .find(|node| node.descriptor.name.as_ref() == "help tooltips")
            .unwrap()
            .descriptor
            .clone()
    });
    assert!(
        visual.update(|window, cx| window.perform_accessibility_request(
            &gpui::AccessibilityRequest {
                id: node.id,
                revision: node.revision,
                action: gpui::AccessibilityAction::Focus
            },
            cx
        ))
    );
    visual.run_until_parked();
    assert!(visual.update(|window, _| {
        window
            .accessibility_nodes()
            .find(|n| n.descriptor.id == node.id)
            .unwrap()
            .descriptor
            .focused
    }));
    visual.simulate_keystrokes("shift-tab");
    visual.run_until_parked();
    assert_eq!(
        visual.rendered_background("open-changelog"),
        Some(gpui::Background::from(gpui::rgb(crate::theme::color_in(
            &*visual,
            crate::theme::PaletteRole::Hover,
        )))),
        "previous tab stop is changelog"
    );
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    assert!(
        visual.update(|window, _| window
            .accessibility_nodes()
            .find(|n| n.descriptor.id == node.id)
            .unwrap()
            .descriptor
            .focused),
        "next tab stop is help"
    );
    for key in ["space", "enter"] {
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held: true,
        });
        visual.run_until_parked();
        assert!(
            !visual.update(|_, cx| crate::tooltips::enabled(cx)),
            "held activation stays off"
        );
    }
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    assert!(
        !visual.update(|_, cx| crate::tooltips::enabled(cx)),
        "Space remains the global transport shortcut"
    );
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(
        visual.update(|_, cx| crate::tooltips::enabled(cx)),
        "Enter activates the focused help toggle"
    );
    visual.simulate_keystrokes("shift-tab enter");
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("changelog-notes").is_some(),
        "shift-tab reaches changelog"
    );
    assert_eq!(
        editor.read_with(visual, |view, _| view.state.as_ref().map(|state| (
            state.revision,
            state.can_undo,
            state.can_redo
        ))),
        revision
    );
}
