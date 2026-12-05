//! GPUI rendering, text shaping, caret/selection painting, and clear-button tooltip for [`TextInput`].
use super::*;
use gpui::{
    App, Bounds, Context, CursorStyle, Element, ElementId, ElementInputHandler, Entity,
    GlobalElementId, LayoutId, MouseButton, PaintQuad, Pixels, ShapedLine, Style, TextRun,
    UnderlineStyle, Window, div, fill, point, prelude::*, px, relative, size,
};

impl gpui::Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let input = div()
            .debug_selector({
                let id = self.config.id.clone();
                move || id.to_string()
            })
            .flex()
            .min_w_0()
            .overflow_hidden()
            .h(px(if self.preserve_source { 16.0 } else { 20.0 }))
            .px_1()
            .items_center()
            .bg(gpui::rgb(self.config.style.raised))
            .font_family(self.config.font_family.clone())
            .text_size(px(self.config.style.font_size))
            .opacity(if self.enabled { 1.0 } else { 0.4 })
            .key_context("hex_text_input")
            .border_1()
            .border_color(gpui::rgb(self.config.style.border))
            .when(self.config.kind == TextInputKind::Search, |input| {
                input.border_0().rounded(px(crate::CONTROL_CORNER_RADIUS))
            })
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down));
        if self.preserve_source {
            input.child(TextInputElement { input: cx.entity() })
        } else {
            input
                .child(
                    div()
                        .debug_selector({
                            let id = format!("{}-text", self.config.id);
                            move || id.clone()
                        })
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(TextInputElement { input: cx.entity() }),
                )
                .child(self.clear_search_slot(window, cx))
        }
    }
}

pub struct TextInputElement {
    pub(super) input: Entity<TextInput>,
}

pub struct PrepaintState {
    line: Option<ShapedLine>,
    pub(super) cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
    origin_x: Pixels,
}

impl IntoElement for TextInputElement {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for TextInputElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> PrepaintState {
        let input = self.input.read(cx);
        let source = input.edit.text();
        let selected = input.edit.selected();
        let style = window.text_style();
        let (text, color) = if source.is_empty() {
            (
                if input.preserve_source {
                    String::new()
                } else {
                    input.config.placeholder.to_string()
                },
                gpui::rgb(input.config.style.muted).into(),
            )
        } else {
            (
                input.config.style.text_case.present(source),
                gpui::rgb(input.config.style.text).into(),
            )
        };
        let run = TextRun {
            len: text.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let marked = input.edit.marked().map(|range| {
            input
                .config
                .style
                .text_case
                .display_offset(source, range.start)
                ..input
                    .config
                    .style
                    .text_case
                    .display_offset(source, range.end)
        });
        let caret_run = TextRun {
            len: 1,
            ..run.clone()
        };
        let runs = if let Some(marked) = marked {
            vec![
                TextRun {
                    len: marked.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked.end - marked.start,
                    underline: Some(UnderlineStyle {
                        color: Some(color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: text.len() - marked.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect()
        } else {
            vec![run]
        };
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(text.into(), font_size, &runs, None);
        let cell_width = window
            .text_system()
            .shape_line(
                "m".into(),
                style.font_size.to_pixels(window.rem_size()),
                &[caret_run],
                None,
            )
            .width
            .max(px(1.0));
        let cursor_x = line.x_for_index(
            input
                .config
                .style
                .text_case
                .display_offset(source, input.edit.cursor()),
        );
        let max_cursor_x = (bounds.size.width - cell_width).max(px(0.0));
        let text_shift = if cursor_x > max_cursor_x {
            cursor_x - max_cursor_x
        } else if cursor_x < px(0.0) {
            cursor_x
        } else {
            px(0.0)
        };
        let origin_x = bounds.left() - text_shift;
        let cursor = if selected.is_empty() {
            Some(fill(
                Bounds::new(
                    point(origin_x + cursor_x, bounds.top()),
                    size(
                        cell_width.min(bounds.size.width),
                        bounds.bottom() - bounds.top(),
                    ),
                ),
                gpui::rgb(input.config.style.accent),
            ))
        } else {
            None
        };
        let selection = if selected.is_empty() {
            None
        } else {
            Some(fill(
                Bounds::from_corners(
                    point(
                        origin_x
                            + line.x_for_index(
                                input
                                    .config
                                    .style
                                    .text_case
                                    .display_offset(source, selected.start),
                            ),
                        bounds.top(),
                    ),
                    point(
                        origin_x
                            + line.x_for_index(
                                input
                                    .config
                                    .style
                                    .text_case
                                    .display_offset(source, selected.end),
                            ),
                        bounds.bottom(),
                    ),
                ),
                gpui::rgb(input.config.style.selection),
            ))
        };
        PrepaintState {
            line: Some(line),
            cursor,
            selection,
            origin_x,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        state: &mut PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let input = self.input.read(cx);
        if input.mouse_selection.is_some() && input.enabled && input.focus.is_focused(window) {
            window.renew_pointer_capture(self.input.entity_id(), CursorStyle::IBeam);
        }
        let focus = input.focus.clone();
        if input.enabled {
            window.handle_input(
                &focus,
                ElementInputHandler::new(bounds, self.input.clone()),
                cx,
            );
        }
        if focus.is_focused(window)
            && let Some(selection) = state.selection.take()
        {
            window.paint_quad(selection);
        }
        if focus.is_focused(window)
            && self.input.read(cx).enabled
            && let Some(cursor) = state.cursor.take()
        {
            let activity = self.input.read(cx).caret_activity;
            crate::text_caret::paint(cursor, self.input.entity_id(), activity, window, cx);
        }
        if let Some(line) = state.line.take() {
            let _ = line.paint(
                point(state.origin_x, bounds.top()),
                window.line_height(),
                window,
                cx,
            );
            self.input.update(cx, |input, _| {
                input.last_layout = Some(line);
                input.last_bounds = Some(bounds);
                input.last_origin_x = Some(state.origin_x);
            });
        }
    }
}

pub(super) struct InputTooltip {
    pub(super) label: gpui::SharedString,
    pub(super) style: ControlStyle,
    pub(super) font: gpui::SharedString,
}

impl gpui::Render for InputTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .bg(gpui::rgb(self.style.raised))
            .border_1()
            .border_color(gpui::rgb(self.style.border))
            .font_family(self.font.clone())
            .text_size(px(self.style.font_size))
            .text_color(gpui::rgb(self.style.text))
            .child(self.label.clone())
    }
}
