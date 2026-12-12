//! Floating brush-selector and mark-type editor modal overlays.
use super::*;

impl EditorView {
    fn clear_track_marks_button(
        &self,
        entry: &MarkMenuEntry,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let FocalMarkTarget::Existing(mark_type) = entry.target else {
            return None;
        };
        let track = self.selected_track?;
        let owner = self.state.as_ref()?.project.track(track)?;
        if !owner
            .focal_ranges()
            .iter()
            .any(|r| r.mark_type() == mark_type)
        {
            return None;
        }
        let hint = format!("clear all {} marks on {}", entry.name, owner.name());
        let theme = theme::ActiveTheme::get(cx);
        let muted = theme::color_in(theme, theme::PaletteRole::Muted);
        let text = theme::color_in(theme, theme::PaletteRole::Text);
        Some(
            div()
                .id(("mark-clear-track", index))
                .debug_selector(move || format!("mark-clear-track-{index}"))
                .flex_shrink_0()
                .cursor_pointer()
                .px(px(5.0))
                .rounded(px(3.0))
                .text_xs()
                .text_color(rgb(muted))
                .hover(move |el| el.text_color(rgb(text)))
                .tooltip(move |_, cx| {
                    cx.new(|_| MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: theme::text(&hint),
                    })
                    .into()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        if view.selected_track != Some(track) || view.edit_pending() {
                            return;
                        }
                        if let Some(hold) = &mut view.interaction.focal_delete.key_hold {
                            hold.committed = true;
                            hold.picker_open = false;
                        }
                        view.enqueue(Request::Edit(Command::from(
                            hex_project::TrackCommand::ClearTrackMarks { track, mark_type },
                        )));
                        cx.notify();
                    }),
                )
                .child(theme::text("×"))
                .into_any_element(),
        )
    }

    /// Lightweight floating brush selector shown while holding `'`.
    pub(in crate::editor) fn focal_mark_menu_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let hold = self
            .interaction
            .focal_delete
            .key_hold
            .as_ref()
            .filter(|hold| hold.picker_open)?;
        let items = self.mark_menu_items();
        let (left, top) = Self::clamped_picker_origin(hold.anchor, items.len(), window);
        let active_theme = theme::ActiveTheme::get(cx);
        let surface = theme::color_in(active_theme, theme::PaletteRole::Surface);
        let border = theme::color_in(active_theme, theme::PaletteRole::Border);
        let text_color = theme::color_in(active_theme, theme::PaletteRole::Text);
        let muted = theme::color_in(active_theme, theme::PaletteRole::Muted);
        let highlighted = hold.highlighted.min(items.len().saturating_sub(1));

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .px(px(4.0))
            .pb(px(4.0))
            .border_b_1()
            .border_color(Hsla::from(rgb(border)).alpha(0.6))
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(rgb(muted))
                    .child(theme::text("mark brush")),
            );

        let mut rows = div().flex().flex_col().gap(px(2.0)).pt(px(4.0));
        for (index, entry) in items.iter().enumerate() {
            let accent = theme::element_colors(active_theme, entry.color).accent;
            let is_highlighted = index == highlighted;
            let row = div()
                .id(("mark-type-row", index))
                .debug_selector(move || format!("mark-type-row-{index}"))
                .flex()
                .items_center()
                .gap(px(6.0))
                .px(px(6.0))
                .py(px(4.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .when(is_highlighted, |el| {
                    el.bg(Hsla::from(rgb(accent)).alpha(0.22))
                        .border_l_2()
                        .border_color(rgb(accent))
                })
                .when(!is_highlighted, |el| {
                    el.border_l_2().border_color(gpui::transparent_black())
                })
                .on_mouse_move(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    view.highlight_mark_menu_index(index, cx);
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.select_brush_from_picker(index, cx);
                    }),
                )
                .child(
                    div()
                        .w(px(9.0))
                        .h(px(9.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(rgb(accent)),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_xs()
                        .text_color(rgb(text_color))
                        .line_clamp(1)
                        .text_ellipsis()
                        .child(theme::text(&entry.name)),
                )
                .children(self.clear_track_marks_button(entry, index, cx))
                .when(is_highlighted, |el| {
                    el.child(
                        div()
                            .debug_selector(move || format!("mark-type-row-active-{index}"))
                            .w(px(0.0))
                            .h(px(0.0)),
                    )
                });
            rows = rows.children([row]);
        }

        let footer_hint = div()
            .mt(px(4.0))
            .pt(px(4.0))
            .border_t_1()
            .border_color(Hsla::from(rgb(border)).alpha(0.4))
            .text_size(px(9.0))
            .text_color(rgb(muted))
            .child(theme::text("↑/↓ or hover · release ' to select"));

        Some(
            div()
                .id("focal-mark-menu")
                .debug_selector(|| "focal-mark-menu".into())
                .absolute()
                .left(px(left))
                .top(px(top))
                .occlude()
                .w(px(PICKER_WIDTH))
                .p(px(6.0))
                .rounded(px(6.0))
                .bg(rgb(surface))
                .border_1()
                .border_color(rgb(border))
                .shadow_md()
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .children([header, rows, footer_hint])
                .into_any_element(),
        )
    }

    /// Centered modal for adding, renaming, recoloring, and deleting mark types
    /// (opened by right-clicking the toolbar `'` button).
    pub(in crate::editor) fn focal_mark_editor_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let modal = self.interaction.focal_delete.editor_modal.as_ref()?;
        let modal_focus = modal.focus.clone();
        let items = self.mark_menu_items();
        let active_index = self.active_mark_menu_index(&items);
        let active_theme = theme::ActiveTheme::get(cx);
        let surface = theme::color_in(active_theme, theme::PaletteRole::Surface);
        let border = theme::color_in(active_theme, theme::PaletteRole::Border);
        let text_color = theme::color_in(active_theme, theme::PaletteRole::Text);
        let muted = theme::color_in(active_theme, theme::PaletteRole::Muted);
        let can_add = self.can_add_mark_type() && modal.editing.is_none();

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .pb(px(6.0))
            .border_b_1()
            .border_color(Hsla::from(rgb(border)).alpha(0.6))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(text_color))
                    .child(theme::text("track mark types")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .when(can_add, |el| {
                        el.child(
                            div()
                                .id("mark-type-add-button")
                                .debug_selector(|| "mark-type-add-button".into())
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(3.0))
                                .text_size(px(10.0))
                                .text_color(rgb(text_color))
                                .border_1()
                                .border_color(Hsla::from(rgb(border)).alpha(0.75))
                                .hover(|s| s.bg(Hsla::from(rgb(border)).alpha(0.45)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.begin_add_mark_type(window, cx);
                                    }),
                                )
                                .child(theme::text("+ add")),
                        )
                    })
                    .child(
                        div()
                            .id("mark-type-editor-close")
                            .debug_selector(|| "mark-type-editor-close".into())
                            .cursor_pointer()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .text_xs()
                            .text_color(rgb(muted))
                            .hover(|s| s.text_color(rgb(text_color)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, _, window, cx| {
                                    cx.stop_propagation();
                                    view.close_mark_type_editor(window, cx);
                                }),
                            )
                            .child(theme::text("×")),
                    ),
            );

        let mut rows = div()
            .id("mark-type-editor-rows")
            .flex()
            .flex_col()
            .gap(px(2.0))
            .pt(px(6.0))
            .max_h(px(280.0))
            .overflow_y_scroll();
        for (index, entry) in items.iter().enumerate() {
            let accent = theme::element_colors(active_theme, entry.color).accent;
            let is_active = index == active_index;
            let row = div()
                .id(("mark-type-editor-row", index))
                .debug_selector(move || format!("mark-type-editor-row-{index}"))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .px(px(6.0))
                .py(px(4.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .when(is_active, |el| {
                    el.bg(Hsla::from(rgb(accent)).alpha(0.18))
                        .border_l_2()
                        .border_color(rgb(accent))
                })
                .when(!is_active, |el| {
                    el.border_l_2()
                        .border_color(gpui::transparent_black())
                        .hover(|s| s.bg(Hsla::from(rgb(border)).alpha(0.25)))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.select_brush_in_editor(index, cx);
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .w(px(10.0))
                                .h(px(10.0))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(rgb(accent)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_xs()
                                .text_color(rgb(text_color))
                                .line_clamp(1)
                                .text_ellipsis()
                                .child(theme::text(&entry.name)),
                        ),
                )
                .children(self.clear_track_marks_button(entry, index, cx))
                .when(
                    entry.target != FocalMarkTarget::Existing(MarkTypeId::MUTE),
                    |row| {
                        row.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(3.0))
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .id(("mark-type-edit", index))
                                        .debug_selector(move || format!("mark-type-edit-{index}"))
                                        .cursor_pointer()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(3.0))
                                        .text_size(px(10.0))
                                        .text_color(rgb(muted))
                                        .hover(|s| {
                                            s.text_color(rgb(text_color))
                                                .bg(Hsla::from(rgb(border)).alpha(0.45))
                                        })
                                        .tooltip(|_, cx| {
                                            cx.new(|_| MiniTooltip {
                                                kind: crate::tooltips::Kind::Identification,
                                                description: theme::text("edit mark type"),
                                            })
                                            .into()
                                        })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |view, _, window, cx| {
                                                cx.stop_propagation();
                                                view.begin_edit_mark_type(index, window, cx);
                                            }),
                                        )
                                        .child(theme::text("edit")),
                                )
                                .child(
                                    div()
                                        .id(("mark-type-delete", index))
                                        .debug_selector(move || format!("mark-type-delete-{index}"))
                                        .cursor_pointer()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(3.0))
                                        .text_size(px(10.0))
                                        .text_color(rgb(muted))
                                        .hover(|s| {
                                            s.text_color(rgb(text_color))
                                                .bg(Hsla::from(rgb(border)).alpha(0.45))
                                        })
                                        .tooltip(|_, cx| {
                                            cx.new(|_| MiniTooltip {
                                                kind: crate::tooltips::Kind::Identification,
                                                description: theme::text(
                                                    "delete this type and its marks on all tracks",
                                                ),
                                            })
                                            .into()
                                        })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |view, _, window, cx| {
                                                cx.stop_propagation();
                                                view.delete_mark_type_at(index, window, cx);
                                            }),
                                        )
                                        .child(theme::text("delete type")),
                                ),
                        )
                    },
                );
            rows = rows.children([row]);
        }

        let editor_panel = modal.editing.as_ref().map(|editing| {
            let (title, selected_color, input) = match editing {
                MarkTypeInlineEdit::Add { color, input } => ("new mark type", *color, input),
                MarkTypeInlineEdit::Rename { color, input, .. } => {
                    ("edit mark type", *color, input)
                }
            };
            let mut swatches = div().flex().items_center().gap(px(5.0)).py(px(2.0));
            for (swatch_index, color) in ElementColor::TRACK_CHOICES.into_iter().enumerate() {
                let swatch_rgb = theme::element_colors(active_theme, color).accent;
                let selected = color == selected_color;
                let swatch_key = color.key();
                let swatch = div()
                    .id(("mark-type-swatch", swatch_index))
                    .debug_selector(move || format!("mark-type-swatch-{swatch_key}"))
                    .w(px(16.0))
                    .h(px(16.0))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(rgb(swatch_rgb))
                    .when(selected, |el| el.border_2().border_color(rgb(text_color)))
                    .when(!selected, |el| {
                        el.border_1()
                            .border_color(Hsla::from(rgb(border)).alpha(0.6))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            view.set_editing_mark_color(color, cx);
                        }),
                    );
                swatches = swatches.children([swatch]);
            }

            div()
                .debug_selector(|| "mark-type-inline-editor".into())
                .mt(px(8.0))
                .pt(px(8.0))
                .border_t_1()
                .border_color(Hsla::from(rgb(border)).alpha(0.6))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(rgb(muted))
                        .child(theme::text(title)),
                )
                .child(
                    div()
                        .h(px(24.0))
                        .px(px(6.0))
                        .rounded(px(4.0))
                        .bg(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Background,
                        )))
                        .border_1()
                        .border_color(rgb(border))
                        .flex()
                        .items_center()
                        .children([input.clone()]),
                )
                .children([swatches])
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("mark-type-edit-cancel")
                                .debug_selector(|| "mark-type-edit-cancel".into())
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(3.0))
                                .text_xs()
                                .text_color(rgb(muted))
                                .hover(|s| s.text_color(rgb(text_color)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.cancel_mark_type_edit(window, cx);
                                    }),
                                )
                                .child(theme::text("cancel")),
                        )
                        .child(
                            div()
                                .id("mark-type-edit-save")
                                .debug_selector(|| "mark-type-edit-save".into())
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(3.0))
                                .bg(rgb(
                                    theme::element_colors(active_theme, selected_color).accent
                                ))
                                .text_xs()
                                .text_color(rgb(theme::color_in(
                                    active_theme,
                                    theme::PaletteRole::Background,
                                )))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.commit_mark_type_edit(window, cx);
                                    }),
                                )
                                .child(theme::text("save")),
                        ),
                )
        });

        let footer_hint = div()
            .mt(px(8.0))
            .pt(px(6.0))
            .border_t_1()
            .border_color(Hsla::from(rgb(border)).alpha(0.4))
            .text_size(px(9.0))
            .text_color(rgb(muted))
            .child(theme::text(
                "tap ' brush mode · hold ' select brush · esc close",
            ));

        let card = div()
            .id("mark-type-editor-modal")
            .debug_selector(|| "mark-type-editor-modal".into())
            .w(px(EDITOR_WIDTH))
            .p(px(10.0))
            .rounded(px(6.0))
            .bg(rgb(surface))
            .border_1()
            .border_color(rgb(border))
            .shadow_md()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_mouse_move(|_, _, cx| cx.stop_propagation())
            .child(header)
            .child(rows)
            .children(editor_panel)
            .child(footer_hint);

        Some(
            div()
                .modal_mouse()
                .id("mark-type-editor-backdrop")
                .debug_selector(|| "mark-type-editor-backdrop".into())
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::modal_backdrop(active_theme))
                .track_focus(&modal_focus)
                .key_context("hex_mark_editor")
                .on_key_down(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_mark_type_editor(window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_mark_type_editor(window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_mark_type_editor(window, cx);
                    }),
                )
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(card)
                .into_any_element(),
        )
    }
}
