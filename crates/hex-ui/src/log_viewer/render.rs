//! GPUI rendering implementation for the diagnostic session log viewer.
use super::*;

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_theme = theme::ActiveTheme::get(cx);
        let snapshot = self.snapshot.clone();
        let rows = self.rows.clone();
        let selection = self
            .anchor
            .zip(self.selection)
            .map(|(a, b)| a.min(b)..=a.max(b));
        let list = uniform_list(
            "log-rows",
            rows.len(),
            cx.processor(move |_view, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|index| {
                        let line = rows
                            .get(index)
                            .and_then(|i| snapshot.as_ref()?.lines.get(*i))?;
                        let time = line
                            .event
                            .as_ref()
                            .map(|event| format_time(event.unix_nanos))
                            .unwrap_or_default();
                        let display: String = line.text.chars().take(1800).collect();
                        let selected = selection
                            .as_ref()
                            .is_some_and(|range| range.contains(&index));
                        let background = active_theme.color(if selected {
                            theme::PaletteRole::Hover
                        } else {
                            theme::PaletteRole::Background
                        });
                        let foreground = theme::readable_text(
                            background,
                            active_theme.color(theme::PaletteRole::Text),
                        );
                        let secondary = theme::readable_text(
                            background,
                            active_theme.color(theme::PaletteRole::Muted),
                        );
                        let (level, color) = level_badge(line);
                        let badge = theme::element_colors(active_theme, color);
                        let category: String = line
                            .event
                            .as_ref()
                            .map_or("—", |event| event.category.as_str())
                            .chars()
                            .take(24)
                            .collect();
                        Some(
                            div()
                                .id(("log-line", index))
                                .debug_selector(move || format!("log-row-{index}"))
                                .h(px(22.0))
                                .w_full()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .px(px(8.0))
                                .overflow_hidden()
                                .bg(rgb(background))
                                .text_color(rgb(foreground))
                                .child(
                                    div()
                                        .w(px(92.0))
                                        .flex_shrink_0()
                                        .text_color(rgb(secondary))
                                        .child(theme::text(time)),
                                )
                                .child(
                                    div()
                                        .debug_selector(move || format!("log-level-{index}"))
                                        .w(px(60.0))
                                        .h(px(18.0))
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(2.0))
                                        .bg(rgb(badge.accent))
                                        .text_color(rgb(badge.accent_text))
                                        .child(theme::text(level)),
                                )
                                .child(
                                    div()
                                        .debug_selector(move || format!("log-category-{index}"))
                                        .w(px(80.0))
                                        .flex_shrink_0()
                                        .truncate()
                                        .text_color(rgb(secondary))
                                        .child(theme::text(hex_session::service::text::verbatim(
                                            category,
                                        ))),
                                )
                                .child(
                                    div()
                                        .debug_selector(move || format!("log-message-{index}"))
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(display),
                                )
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(
                                        move |view: &mut Viewer,
                                              event: &gpui::MouseDownEvent,
                                              _,
                                              cx| {
                                            if !event.modifiers.shift || view.anchor.is_none() {
                                                view.anchor = Some(index);
                                            }
                                            view.selection = Some(index);
                                            cx.notify();
                                        },
                                    ),
                                ),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .h_full()
        .min_h_0()
        .w_full()
        .track_scroll(self.scroll.clone());
        let session = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let status = self.status.clone();
        let detail = self
            .selection
            .and_then(|selection| self.rows.get(selection))
            .and_then(|index| self.snapshot.as_ref()?.lines.get(*index))
            .map(|line| {
                let mut text: String = line.text.chars().take(16_384).collect();
                if text.len() < line.text.len() {
                    text.push_str("\n[display clipped]");
                }
                gpui::SharedString::from(text)
            })
            .unwrap_or_else(|| theme::text("select a line to inspect it"));
        div()
            .size_full()
            .flex()
            .flex_col()
            .capture_action(
                cx.listener(|view, _: &crate::editor::SearchBrowser, window, cx| {
                    view.focus_search(window, cx);
                    cx.stop_propagation();
                }),
            )
            .font_family(theme::FONT_FAMILY)
            .text_size(px(11.0))
            .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
            .bg(rgb(active_theme.color(theme::PaletteRole::Background)))
            .child(
                div()
                    .relative()
                    .h(px(34.0))
                    .pl(px(theme::TITLEBAR_LEADING_INSET))
                    .pr(px(theme::TITLEBAR_TRAILING_INSET))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .children(crate::window_chrome::windows_drag_region(
                        window, 34.0, None,
                    ))
                    .child(theme::text("diagnostic log · utc"))
                    .child(
                        control(active_theme, "previous session")
                            .when(cfg!(target_os = "windows"), |btn| btn.occlude())
                            .on_click(cx.listener(|view, _, _, cx| view.shift_session(-1, cx))),
                    )
                    .child(
                        control(active_theme, "next session")
                            .when(cfg!(target_os = "windows"), |btn| btn.occlude())
                            .on_click(cx.listener(|view, _, _, cx| view.shift_session(1, cx))),
                    )
                    .child(div().flex_1().overflow_hidden().child(session))
                    .child(
                        control(active_theme, "refresh")
                            .when(cfg!(target_os = "windows"), |btn| btn.occlude())
                            .on_click(cx.listener(|view, _, _, cx| view.reload(cx))),
                    )
                    .child(
                        control(active_theme, "report...")
                            .when(cfg!(target_os = "windows"), |btn| btn.occlude())
                            .debug_selector(|| "log-report".into())
                            .on_click(cx.listener(|view, _, _, cx| {
                                if !crate::editor::issue_report::open_from_app(cx) {
                                    view.status = "open an editor window to submit a report".into();
                                    cx.notify();
                                }
                            })),
                    )
                    .children(crate::window_chrome::windows_caption_controls(
                        active_theme,
                        window,
                        34.0,
                        None,
                        None,
                    )),
            )
            .child(
                div()
                    .h(px(34.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        control(active_theme, &format!("level: {}", LEVELS[self.level].0))
                            .debug_selector(|| "log-level-filter".into())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.level = (view.level + 1) % LEVELS.len();
                                view.filter(cx);
                            })),
                    )
                    .child(
                        control(
                            active_theme,
                            &format!("category: {}", CATEGORIES[self.category]),
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.category = (view.category + 1) % CATEGORIES.len();
                            view.filter(cx);
                        })),
                    )
                    .child(
                        control(active_theme, WINDOWS[self.window].0).on_click(cx.listener(
                            |view, _, _, cx| {
                                view.window = (view.window + 1) % WINDOWS.len();
                                view.filter(cx);
                            },
                        )),
                    )
                    .child(div().w(px(250.0)).child(self.query.clone()))
                    .child(
                        control(active_theme, "copy selection")
                            .on_click(cx.listener(|view, _, _, cx| view.copy_selection(cx))),
                    )
                    .child(
                        control(active_theme, "copy all")
                            .debug_selector(|| "log-copy-all".into())
                            .on_click(cx.listener(|view, _, _, cx| view.copy_all(cx))),
                    )
                    .child(
                        control(active_theme, "bottom")
                            .debug_selector(|| "log-bottom".into())
                            .on_click(cx.listener(|view, _, _, cx| {
                                if !view.rows.is_empty() {
                                    view.scroll.scroll_to_item(
                                        view.rows.len() - 1,
                                        gpui::ScrollStrategy::Bottom,
                                    );
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .child(
                div()
                    .h(px(28.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        control(active_theme, "older lines")
                            .on_click(cx.listener(|view, _, _, cx| view.shift_page(true, cx))),
                    )
                    .child(
                        control(active_theme, "newer lines")
                            .on_click(cx.listener(|view, _, _, cx| view.shift_page(false, cx))),
                    )
                    .child(theme::text(format!(
                        "page {} · filters apply to this page",
                        self.page.saturating_add(1)
                    ))),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(div().flex_1().min_w_0().h_full().child(list))
                    .child(self.log_scrollbar(cx)),
            )
            .child(
                div()
                    .id("log-detail")
                    .h(px(96.0))
                    .px(px(8.0))
                    .overflow_y_scroll()
                    .border_t_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                    .child(detail),
            )
            .child(
                div()
                    .h(px(28.0))
                    .px(px(8.0))
                    .overflow_hidden()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(status),
            )
    }
}

fn control(active_theme: theme::ActiveTheme, label: &str) -> gpui::Stateful<gpui::Div> {
    hex_widgets::action(theme::text(label), theme::action_style(active_theme))
        .id(gpui::SharedString::from(label.to_owned()))
        .h(px(22.0))
        .px(px(7.0))
}
