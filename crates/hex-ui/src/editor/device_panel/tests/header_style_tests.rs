use super::*;

fn assert_outline(
    visual: &mut VisualTestContext,
    device: DeviceId,
    selected: bool,
) -> Bounds<Pixels> {
    let selector = Box::leak(format!("device-shell-{}", device.value()).into_boxed_str());
    let bounds = visual.debug_bounds(selector).expect("visible device shell");
    let scale = visual.update(|window, _| window.scale_factor());
    let (color, widths, _) = visual
        .rendered_border(selector)
        .expect("one completed shell stroke");
    assert_eq!(
        color,
        gpui::Hsla::from(rgb(theme::color_in(
            &*visual,
            if selected {
                theme::PaletteRole::Secondary
            } else {
                theme::PaletteRole::Border
            }
        ))),
        "only the selected shell uses the highlight token: device={device:?}, selected={selected}"
    );
    assert_ne!(
        color,
        gpui::Hsla::from(rgb(theme::color_in(&*visual, theme::PaletteRole::Surface))),
        "body-colored paint cannot show an outline"
    );
    let stroke = px(hex_widgets::DEVICE_FRAME_BORDER_WIDTH).scale(scale);
    assert_eq!(
        [widths.top, widths.right, widths.bottom, widths.left],
        [stroke; 4]
    );
    let (corners, _) = visual
        .rendered_surface_geometry(selector)
        .expect("rounded shell fill");
    let radius = px(hex_widgets::DEVICE_CORNER_RADIUS).scale(scale);
    assert_eq!(
        [
            corners.top_left,
            corners.top_right,
            corners.bottom_right,
            corners.bottom_left
        ],
        [radius; 4]
    );
    assert_eq!(
        visual.rendered_background(selector),
        Some(rgb(theme::color_in(&*visual, theme::PaletteRole::Surface)).into()),
        "selection must keep the body neutral"
    );
    let physical = bounds.scale(scale);
    // GPUI can split a rounded stroke into several masked scene fragments.
    // Inspect their completed coverage rather than requiring the last fragment
    // (often only the rounded top strip) to cover the whole frame.
    let layers = visual.rendered_quad_paint_layers(selector, true);
    let pane = visual.debug_bounds("device-panel");
    let rail = visual.debug_bounds("device-chain-scroll");
    assert_eq!(
        visual.rendered_background("device-chain-scroll"),
        Some(rgb(theme::color_in(&*visual, theme::PaletteRole::Border)).into()),
        "the shared rail stays recessed behind the neutral device shell"
    );
    assert!(
        layers
            .iter()
            .any(|(_, mask)| mask.top() <= physical.top()
                && mask.bottom() >= physical.top() + stroke)
            && layers
                .iter()
                .any(|(_, mask)| mask.top() <= physical.bottom() - stroke
                    && mask.bottom() >= physical.bottom()),
        "both horizontal strokes must fit the actual pane across scene fragments: {layers:?}, shell={physical:?}, pane={pane:?}, rail={rail:?}"
    );
    bounds
}

#[gpui::test]
fn device_shell_outline_is_visible_rounded_and_tracks_selection_across_owners(
    cx: &mut TestAppContext,
) {
    cx.update(|app| theme::apply_preferences_in(app, hex_preferences::ThemePreferences::default()));
    let (service, state, track, effect, _, _) = actor_utility_fixture();
    let instrument = state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    for (width, height) in [(1280.0, 700.0), (960.0, 600.0)] {
        editor.update(cx, |view, cx| {
            view.device_panel.select_only(None);
            cx.notify();
        });
        visual.simulate_resize(size(px(width), px(height)));
        visual.run_until_parked();
        let before = [instrument, effect].map(|id| assert_outline(&mut visual, id, false));
        editor.update(cx, |view, cx| {
            view.device_panel.selected_device = Some(effect);
            cx.notify();
        });
        visual.run_until_parked();
        editor.read_with(cx, |view, _| assert!(view.device_panel.is_selected(effect)));
        for (id, previous) in [instrument, effect].into_iter().zip(before) {
            assert_eq!(
                assert_outline(&mut visual, id, id == effect).size,
                previous.size,
                "selection cannot change shell metrics"
            );
        }
    }
    cx.update(|app| {
        theme::apply_preferences_in(
            app,
            hex_preferences::ThemePreferences {
                background: hex_preferences::RgbColor::new(225, 229, 238),
                text: hex_preferences::RgbColor::new(24, 27, 34),
                primary: hex_preferences::RgbColor::new(145, 25, 45),
                secondary: hex_preferences::RgbColor::new(16, 70, 145),
                ..hex_preferences::ThemePreferences::default()
            },
        );
    });
    let (service, state, track, return_id, device, _) = actor_return_utility_fixture();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    editor.update(cx, |view, cx| {
        view.session_grid.focused_return = Some(return_id);
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(960.0), px(680.0)));
    visual.run_until_parked();
    editor.update(cx, |view, cx| {
        view.device_panel.select_only(Some(device));
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(cx, |view, _| assert!(view.device_panel.is_selected(device)));
    assert_outline(&mut visual, device, true);
}
