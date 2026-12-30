//! A revision-bound draft. Only Apply publishes a complete modulation edit.
use super::*;
use gpui::{FocusHandle, PathBuilder, canvas, point};
use theme::PaletteRole;

pub(in crate::editor::device_panel) struct Draft {
    target: AddModulatorTarget,
    source: ModulationSourceId,
    settings: curve::Settings,
    previous: Option<(usize, i8)>,
    focus: FocusHandle,
    restore: Option<FocusHandle>,
}

pub(super) fn open(
    view: &mut EditorView,
    target: AddModulatorTarget,
    source: ModulationSourceId,
    settings: curve::Settings,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    if !target.current(view) || !finalize_controls(view, cx) {
        return;
    }
    let restore = window.focused(cx);
    let focus = cx.focus_handle();
    window.focus(&focus);
    view.device_panel.curve_editor = Some(Draft {
        target,
        source,
        settings,
        previous: None,
        focus,
        restore,
    });
    cx.notify();
}

fn close(view: &mut EditorView, apply: bool, window: &mut Window, cx: &mut Context<EditorView>) {
    let Some(draft) = view.device_panel.curve_editor.take() else {
        return;
    };
    if let Some(focus) = draft.restore {
        window.focus(&focus);
    }
    let target = draft.target;
    if apply && target.current(view) {
        submit(
            view,
            target.generation,
            target.revision,
            target.device,
            Edit::Curve(draft.source, draft.settings),
        );
    }
    cx.notify();
}

const LENGTHS: [(u8, &str); 7] = [
    (1, "1/16"),
    (2, "1/8"),
    (4, "1/4"),
    (8, "1/2"),
    (16, "1/1"),
    (32, "2/1"),
    (64, "4/1"),
];
pub(super) fn length_label(length: u8) -> &'static str {
    LENGTHS
        .iter()
        .find(|(n, _)| *n == length)
        .map_or("?", |(_, label)| label)
}

fn stroke(settings: &mut curve::Settings, previous: Option<(usize, i8)>, (x, y): (usize, i8)) {
    if let Some((start, value)) = previous
        && start != x
    {
        for i in start.min(x)..=start.max(x) {
            let t = (i as f32 - start as f32) / (x as f32 - start as f32);
            settings.points[i] =
                (f32::from(value) + (f32::from(y) - f32::from(value)) * t).round() as i8;
        }
    }
    settings.points[x] = y;
}

fn paint(
    view: &mut EditorView,
    pos: Point<Pixels>,
    bounds: Bounds<Pixels>,
    cx: &mut Context<EditorView>,
) {
    let Some(draft) = view.device_panel.curve_editor.as_mut() else {
        return;
    };
    let x = ((pos.x - bounds.left()) / bounds.size.width).clamp(0., 1.);
    let y = ((pos.y - bounds.top()) / bounds.size.height).clamp(0., 1.);
    let next = (
        (x * (curve::CURVE_POINTS - 1) as f32).round() as usize,
        (127. - 254. * y).round() as i8,
    );
    stroke(&mut draft.settings, draft.previous, next);
    draft.previous = Some(next);
    cx.notify();
}

fn graph(settings: curve::Settings, accent: u32, cx: &mut Context<EditorView>) -> Stateful<Div> {
    let theme = theme::ActiveTheme::get(cx);
    let bounds = std::rc::Rc::new(std::cell::Cell::new(Bounds::default()));
    let area = bounds.clone();
    div()
        .id("curve-paint")
        .debug_selector(|| "curve-paint".into())
        .w_full()
        .h(px(208.))
        .bg(rgb(theme.color(PaletteRole::Background)))
        .cursor(gpui::CursorStyle::Crosshair)
        .child(
            canvas(
                move |bounds, _, _| area.set(bounds),
                move |bounds, _, window, _| {
                    let pos = |x: f32, y: f32| {
                        point(
                            bounds.left() + bounds.size.width * x,
                            bounds.top() + bounds.size.height * y,
                        )
                    };
                    let mut grid = PathBuilder::stroke(px(1.));
                    for i in 1..16 {
                        let x = i as f32 / 16.;
                        grid.move_to(pos(x, 0.));
                        grid.line_to(pos(x, 1.));
                    }
                    for y in [0.25, 0.75] {
                        grid.move_to(pos(0., y));
                        grid.line_to(pos(1., y));
                    }
                    if let Ok(path) = grid.build() {
                        window.paint_path(path, rgb(theme.color(PaletteRole::Border)));
                    }
                    let mut axis = PathBuilder::stroke(px(1.));
                    axis.move_to(pos(0., 0.5));
                    axis.line_to(pos(1., 0.5));
                    for x in [0.25, 0.5, 0.75] {
                        axis.move_to(pos(x, 0.));
                        axis.line_to(pos(x, 1.));
                    }
                    if let Ok(path) = axis.build() {
                        window.paint_path(
                            path,
                            gpui::Hsla::from(rgb(theme.color(PaletteRole::Muted))).opacity(0.65),
                        );
                    }
                    let mut line = PathBuilder::stroke(px(2.5));
                    let mut fill = PathBuilder::fill();
                    let zero = if settings.options.positive { 1. } else { 0.5 };
                    fill.move_to(pos(0., zero));
                    for (i, v) in settings.points.iter().enumerate() {
                        let p = pos(
                            i as f32 / (curve::CURVE_POINTS - 1) as f32,
                            0.5 - f32::from(*v) / 254.,
                        );
                        if i == 0 {
                            line.move_to(p);
                        } else {
                            line.line_to(p);
                        }
                        fill.line_to(p);
                    }
                    fill.line_to(pos(1., zero));
                    fill.close();
                    if let Ok(path) = fill.build() {
                        window.paint_path(path, gpui::Hsla::from(rgb(accent)).opacity(0.18));
                    }
                    if let Ok(path) = line.build() {
                        window.paint_path(path, rgb(accent));
                    }
                },
            )
            .size_full(),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener({
                let bounds = bounds.clone();
                move |view, event: &gpui::MouseDownEvent, _, cx| {
                    if let Some(draft) = &mut view.device_panel.curve_editor {
                        draft.previous = None;
                    }
                    paint(view, event.position, bounds.get(), cx);
                    cx.stop_propagation();
                }
            }),
        )
        .on_mouse_move(
            cx.listener(move |view, event: &gpui::MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left)
                    && view
                        .device_panel
                        .curve_editor
                        .as_ref()
                        .is_some_and(|d| d.previous.is_some())
                {
                    paint(view, event.position, bounds.get(), cx);
                }
            }),
        )
}

pub(in crate::editor) fn overlay(
    view: &mut EditorView,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) -> Option<Stateful<Div>> {
    let draft = view.device_panel.curve_editor.as_ref()?;
    if !draft.target.current(view) {
        close(view, false, window, cx);
        return None;
    }
    let settings = draft.settings;
    let active = theme::ActiveTheme::get(cx);
    let accent = active.color(PaletteRole::Primary);
    let button = |key: &str, label: &str| {
        action(active, format!("curve-{key}"), theme::text(label))
            .h(px(24.))
            .px_2()
    };
    let mut lengths = div()
        .flex()
        .gap_1()
        .items_center()
        .child(theme::text("cycle"));
    for (n, label) in LENGTHS {
        lengths = lengths.child(
            button(label, label)
                .when(settings.sixteenths == n, |b| {
                    b.border_1().border_color(rgb(accent))
                })
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(d) = &mut view.device_panel.curve_editor {
                        d.settings.sixteenths = n;
                        cx.notify();
                    }
                })),
        );
    }
    let mut tools = div().flex().gap_1();
    for label in ["duck", "flat", "invert", "smooth"] {
        tools = tools.child(
            button(label, label).on_click(cx.listener(move |view, _, _, cx| {
                let Some(d) = &mut view.device_panel.curve_editor else {
                    return;
                };
                let p = d.settings.points;
                d.settings.points = match label {
                    "duck" => curve::Settings::default().points,
                    "flat" => [0; curve::CURVE_POINTS],
                    "invert" => p.map(|v| -v),
                    _ => std::array::from_fn(|i| {
                        if i == 0 || i == p.len() - 1 {
                            p[i]
                        } else {
                            ((i16::from(p[i - 1]) + 2 * i16::from(p[i]) + i16::from(p[i + 1])) / 4)
                                as i8
                        }
                    }),
                };
                cx.notify();
            })),
        );
    }
    tools = tools
        .child(div().flex_1())
        .child(
            button("cancel", "cancel")
                .on_click(cx.listener(|view, _, window, cx| close(view, false, window, cx))),
        )
        .child(
            button("apply", "apply")
                .border_1()
                .border_color(rgb(accent))
                .on_click(cx.listener(|view, _, window, cx| close(view, true, window, cx))),
        );
    let card = div()
        .w(px(560.))
        .max_w_full()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .rounded_md()
        .border_1()
        .border_color(rgb(active.color(PaletteRole::Border)))
        .bg(rgb(active.color(PaletteRole::Surface)))
        .text_color(rgb(active.color(PaletteRole::Text)))
        .text_size(px(12.))
        .child(
            div()
                .flex()
                .justify_between()
                .child(theme::text("curve"))
                .child(theme::text(if settings.options.positive {
                    "drag to paint · center is 0.5"
                } else {
                    "drag to paint · center is zero"
                })),
        )
        .when(settings.options.unit == curve::Unit::Beats, |panel| {
            panel.child(lengths)
        })
        .child(
            div()
                .flex()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .justify_between()
                        .child(theme::text("+1"))
                        .child(theme::text(if settings.options.positive {
                            "0.5"
                        } else {
                            " 0"
                        }))
                        .child(theme::text(if settings.options.positive {
                            " 0"
                        } else {
                            "-1"
                        })),
                )
                .child(div().flex_1().min_w_0().child(graph(settings, accent, cx))),
        )
        .child(tools);
    Some(
        div()
            .modal_mouse()
            .id("curve-editor")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::modal_backdrop(&*cx))
            .track_focus(&draft.focus)
            .key_context("hex_curve_editor")
            .on_key_down(cx.listener(|view, e: &gpui::KeyDownEvent, window, cx| {
                match e.keystroke.key.as_str() {
                    "escape" => close(view, false, window, cx),
                    "enter" => close(view, true, window, cx),
                    _ => {}
                }
                cx.stop_propagation();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    if let Some(d) = &mut view.device_panel.curve_editor {
                        d.previous = None;
                    }
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .child(card),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fast_reverse_strokes_fill_gaps_without_joining_separate_drags() {
        let mut settings = curve::Settings::default();
        stroke(&mut settings, Some((64, 127)), (0, -127));
        assert_eq!(
            [settings.points[0], settings.points[32], settings.points[64]],
            [-127, 0, 127]
        );
        stroke(&mut settings, None, (64, -127));
        assert_eq!(settings.points[63], 123);
    }
}
