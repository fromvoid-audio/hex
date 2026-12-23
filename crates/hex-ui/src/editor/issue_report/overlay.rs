//! Rendered modal overlay for the in-app issue & feature report dialog.
use super::*;

impl EditorView {
    pub(in crate::editor) fn issue_report_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let state = &self.settings.issue_report;
        if !state.open {
            return None;
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let submitting = state.active_submit_id.is_some();
        let selected_kind = state.kind;
        let include_diagnostics = state.include_diagnostics;
        let show_preview = state.show_preview;
        let preview_loading = matches!(state.preview_status, PreviewStatus::Loading(_));
        let preview_text = gpui::SharedString::from(state.preview_text.clone());

        let mut pills = div().flex().items_center().gap_1();
        for kind in ReportKind::ALL {
            let active = kind == selected_kind;
            let bg = active_theme.color(if active {
                PaletteRole::Primary
            } else {
                PaletteRole::Surface
            });
            let fg = theme::readable_text(
                bg,
                active_theme.color(if active {
                    PaletteRole::Background
                } else {
                    PaletteRole::Text
                }),
            );
            pills = pills.child(
                div()
                    .id(gpui::SharedString::from(format!(
                        "issue-report-kind-{}",
                        kind.as_str()
                    )))
                    .debug_selector(move || format!("issue-report-kind-{}", kind.as_str()))
                    .px_2()
                    .py_1()
                    .rounded(px(3.0))
                    .border_1()
                    .border_color(rgb(active_theme.color(PaletteRole::Border)))
                    .bg(rgb(bg))
                    .text_color(rgb(fg))
                    .text_xs()
                    .cursor_pointer()
                    .child(theme::text(kind.ui_label()))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.set_issue_report_kind(kind, cx);
                    })),
            );
        }

        let mut lines = div()
            .id("issue-report-summary-box")
            .debug_selector(|| "issue-report-summary-box".into())
            .w_full()
            .min_h(px(96.0))
            .max_h(px(220.0))
            .overflow_y_scroll()
            .p_1()
            .rounded(px(3.0))
            .border_1()
            .border_color(rgb(active_theme.color(PaletteRole::Border)))
            .bg(rgb(active_theme.color(PaletteRole::Surface)))
            .flex()
            .flex_col()
            .gap(px(2.0));
        for (idx, line) in state.summary_lines.iter().enumerate() {
            lines = lines.child(
                div()
                    .id(("issue-report-line-row", idx))
                    .w_full()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, _| {
                            view.settings.issue_report.active_line = idx;
                        }),
                    )
                    .child(line.clone()),
            );
        }

        let diag_label = if include_diagnostics {
            "[x] include diagnostic bundle"
        } else {
            "[ ] include diagnostic bundle"
        };
        let preview_toggle_label = if show_preview {
            "hide redacted preview"
        } else {
            "show redacted preview"
        };

        let mut card = div()
            .id("issue-report-card")
            .debug_selector(|| "issue-report-card".into())
            .w_full()
            .max_w(px(620.0))
            .min_w_0()
            .max_h_full()
            .p_3()
            .rounded(px(4.0))
            .border_1()
            .border_color(rgb(active_theme.color(PaletteRole::Border)))
            .bg(rgb(active_theme.color(PaletteRole::Background)))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(theme::text("report issue / request")),
                    )
                    .child(
                        div()
                            .id("close-issue-report")
                            .debug_selector(|| "close-issue-report".into())
                            .px_2()
                            .py_1()
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(active_theme.color(PaletteRole::Muted)))
                            .hover(move |s| s.bg(rgb(active_theme.color(PaletteRole::Hover))))
                            .child(theme::text("close · esc"))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_issue_report(window, cx);
                            })),
                    ),
            )
            .child(pills)
            .child(lines)
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(active_theme.color(PaletteRole::Muted)))
                    .child(theme::text(shortcut!(
                        "enter: new line · ",
                        cmd,
                        "+enter: submit · esc: cancel"
                    ))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .id("issue-report-toggle-diagnostics")
                            .debug_selector(|| "issue-report-toggle-diagnostics".into())
                            .px_1()
                            .py_1()
                            .cursor_pointer()
                            .text_xs()
                            .hover(move |s| s.bg(rgb(active_theme.color(PaletteRole::Hover))))
                            .child(theme::text(diag_label))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.toggle_issue_report_diagnostics(cx);
                            })),
                    )
                    .child(
                        div()
                            .id("issue-report-toggle-preview")
                            .debug_selector(|| "issue-report-toggle-preview".into())
                            .px_1()
                            .py_1()
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(active_theme.color(PaletteRole::Muted)))
                            .hover(move |s| s.bg(rgb(active_theme.color(PaletteRole::Hover))))
                            .child(theme::text(preview_toggle_label))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.toggle_issue_report_preview(cx);
                            })),
                    ),
            );

        if show_preview {
            card = card.child(
                div()
                    .id("issue-report-preview")
                    .debug_selector(|| "issue-report-preview".into())
                    .w_full()
                    .h(px(180.0))
                    .p_2()
                    .overflow_y_scroll()
                    .track_scroll(&state.preview_scroll)
                    .rounded(px(3.0))
                    .border_1()
                    .border_color(rgb(active_theme.color(PaletteRole::Border)))
                    .bg(rgb(active_theme.color(PaletteRole::Surface)))
                    .text_xs()
                    .text_color(rgb(active_theme.color(PaletteRole::Muted)))
                    .when(preview_loading, |el| {
                        el.child(theme::text("updating redacted preview…"))
                    })
                    .child(preview_text),
            );
        }

        if let Some(message) = &state.status_message {
            let color = active_theme.color(if state.status_is_error {
                PaletteRole::Primary
            } else {
                PaletteRole::Muted
            });
            card = card.child(
                div()
                    .id("issue-report-status")
                    .debug_selector(|| "issue-report-status".into())
                    .text_xs()
                    .text_color(rgb(color))
                    .child(theme::text(message)),
            );
        }

        let submit_label = if submitting {
            "submitting…"
        } else {
            "submit"
        };
        card = card.child(
            div()
                .flex()
                .justify_end()
                .items_center()
                .gap_2()
                .child(
                    hex_widgets::action(theme::text("cancel"), theme::action_style(active_theme))
                        .id("issue-report-cancel")
                        .debug_selector(|| "issue-report-cancel".into())
                        .h(px(24.0))
                        .px_2()
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.close_issue_report(window, cx);
                        })),
                )
                .child(
                    hex_widgets::action(
                        theme::text(submit_label),
                        theme::action_style(active_theme),
                    )
                    .id("issue-report-submit")
                    .debug_selector(|| "issue-report-submit".into())
                    .h(px(24.0))
                    .px_2()
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.submit_issue_report(cx);
                    })),
                ),
        );

        Some(
            div()
                .modal_mouse()
                .id("issue-report-overlay")
                .debug_selector(|| "issue-report-overlay".into())
                .absolute()
                .inset_0()
                .pt(px(crate::editor::header::WINDOW_CONTROL_HEIGHT + 12.0))
                .pb_3()
                .px_3()
                .flex()
                .justify_center()
                .items_start()
                .bg(rgb(active_theme.color(PaletteRole::Background)))
                .track_focus(&state.focus)
                .key_context("hex_issue_report")
                .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                    view.handle_summary_key_down(event, window, cx);
                }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(card),
        )
    }
}
