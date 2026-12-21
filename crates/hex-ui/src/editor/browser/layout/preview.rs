//! Browser selected item label, mini-tags strip, and audition preview bar.
use super::*;

impl EditorView {
    pub(in crate::editor::browser) fn browser_selected_label(&self, cx: &App) -> String {
        if self.browser.results_focused
            && self.browser.selected_indices.len() > 1
            && self.browser.section != BrowserSection::ProjectSamples
        {
            return format!("{} items selected", self.browser.selected_indices.len());
        }
        if self.browser.results_focused
            && let Some(sample) = &self.browser.random_context_sample
        {
            return hex_session::service::text::verbatim(&sample.name);
        }
        let item = if self.browser.results_focused {
            self.browser_selected_item(cx)
        } else {
            self.browser_item_at(self.browser.selected_index, cx)
        };
        match item {
            Some(key @ BrowserItemKey::ProjectSample(..)) => self
                .browser_history_index(&key, cx)
                .and_then(|index| {
                    self.browser_project_samples(cx)?
                        .rows
                        .get(index)
                        .map(|row| hex_session::service::text::verbatim(&row.name))
                })
                .unwrap_or_else(|| "no item selected".into()),
            Some(BrowserItemKey::Plugin(path, id)) => self
                .browser_visible_plugins(cx)
                .iter()
                .find(|row| row.module == path && row.class == id)
                .map_or_else(
                    || "no item selected".into(),
                    |row| hex_session::service::text::verbatim(&row.name),
                ),
            Some(BrowserItemKey::Entry(path, _)) => path.file_name().map_or_else(
                || "no item selected".into(),
                |name| hex_session::service::text::verbatim(name.to_string_lossy()),
            ),
            Some(BrowserItemKey::Device(class, id)) => self
                .browser_visible_devices(cx)
                .iter()
                .find(|(candidate, entry)| *candidate == class && entry.type_id == id)
                .map_or_else(
                    || "no item selected".into(),
                    |(_, entry)| entry.name.to_string(),
                ),
            None => "no item selected".into(),
        }
    }

    pub(in crate::editor::browser) fn browser_selection_preview(
        &mut self,
        audition_gain: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let targets = self.browser_selected_tag_targets(cx);
        let mut assigned_set = std::collections::BTreeSet::new();
        for target in &targets {
            if let Some(tags) = self.tags_for_browser_target(target) {
                assigned_set.extend(tags.iter().cloned());
            }
        }

        let mini_height = self.browser.layout.mini_tags_height;
        let resize_entity = cx.entity();
        let resize_handle = div()
            .id("browser-mini-tags-resize")
            .debug_selector(|| "browser-mini-tags-resize".to_owned())
            .absolute()
            .top(px(-2.0))
            .left_0()
            .right_0()
            .h(px(4.0))
            .cursor_row_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    let initial = view.browser.layout.mini_tags_height;
                    view.begin_browser_resize(
                        crate::editor::browser::resize::Divider::MiniTags,
                        event,
                        initial,
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, (), window, cx| {
                        resize_entity.read(cx).renew_browser_resize(
                            crate::editor::browser::resize::Divider::MiniTags,
                            window,
                            resize_entity.entity_id(),
                        );
                    },
                )
                .size_full(),
            );

        let mut chips = div()
            .id("browser-mini-tags-chips")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1();
        if let Some(tag) = self.selected_content_tag(cx)
            && !assigned_set.contains(tag)
        {
            chips = chips.child(
                div()
                    .id("browser-auto-content")
                    .debug_selector(move || format!("browser-auto-content-{tag}"))
                    .px_1()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Secondary)))
                    .child(theme::text(tag)),
            );
        }
        for (idx, tag) in assigned_set.into_iter().enumerate() {
            let targets_for_remove = targets.clone();
            let tag_remove = tag.clone();
            let selector_tag = tag.clone();
            chips = chips.child(
                div()
                    .id(("browser-mini-tag", idx))
                    .debug_selector(move || format!("browser-mini-tag-remove-{selector_tag}"))
                    .cursor_pointer()
                    .px_1()
                    .rounded(px(2.0))
                    .bg(rgb(active_theme.color(theme::PaletteRole::Raised)))
                    .border_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            if !targets_for_remove.is_empty()
                                && view.browser_selected_tag_targets(cx) == targets_for_remove
                            {
                                view.bulk_remove_browser_targets_tag(
                                    &targets_for_remove,
                                    &tag_remove,
                                    cx,
                                );
                            }
                            cx.notify();
                        }),
                    )
                    .child(theme::text(format!("{tag} ×"))),
            );
        }
        if self
            .browser
            .layout
            .mini_tag_input
            .as_ref()
            .is_some_and(|(saved_targets, _)| saved_targets != &targets)
        {
            self.browser.layout.mini_tag_input = None;
            self.browser.layout.mini_tag_error = None;
        }
        if let Some((targets_for_commit, input)) = self.browser.layout.mini_tag_input.clone() {
            let input_for_keys = input.clone();
            chips = chips.child(
                div()
                    .id("browser-mini-tag-input")
                    .debug_selector(|| "browser-mini-tag-input".to_owned())
                    .w(px(72.0))
                    .on_key_down(cx.listener(
                        move |view, event: &gpui::KeyDownEvent, window, cx| {
                            if event.keystroke.modifiers.modified() {
                                return;
                            }
                            match event.keystroke.key.as_str() {
                                "enter" => {
                                    let raw = input_for_keys.read(cx).text().to_owned();
                                    if !targets_for_commit.is_empty()
                                        && view.browser_selected_tag_targets(cx)
                                            == targets_for_commit
                                    {
                                        match view.bulk_add_browser_targets_tag(
                                            &targets_for_commit,
                                            &raw,
                                            cx,
                                        ) {
                                            Ok(_) => {
                                                view.browser.layout.mini_tag_error = None;
                                                view.browser.layout.mini_tag_input = None;
                                                view.browser.results_focus.focus(window);
                                            }
                                            Err(err) => {
                                                view.browser.layout.mini_tag_error =
                                                    Some(err.into());
                                            }
                                        }
                                    } else {
                                        view.browser.layout.mini_tag_input = None;
                                        view.browser.results_focus.focus(window);
                                    }
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                                "escape" => {
                                    view.browser.layout.mini_tag_input = None;
                                    view.browser.layout.mini_tag_error = None;
                                    view.browser.results_focus.focus(window);
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                                _ => {}
                            }
                        },
                    ))
                    .child(input),
            );
        } else {
            let can_add = !targets.is_empty();
            let targets_for_add = targets.clone();
            chips = chips.child(
                div()
                    .id("browser-mini-tag-add")
                    .debug_selector(|| "browser-mini-tag-add".to_owned())
                    .whitespace_nowrap()
                    .flex_shrink_0()
                    .px_1()
                    .rounded(px(2.0))
                    .bg(rgb(active_theme.color(theme::PaletteRole::Background)))
                    .border_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                    .text_xs()
                    .text_color(rgb(active_theme.color(if can_add {
                        theme::PaletteRole::Text
                    } else {
                        theme::PaletteRole::Muted
                    })))
                    .when(can_add, |btn| btn.cursor_pointer())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            if targets_for_add.is_empty()
                                || view.browser_selected_tag_targets(cx) != targets_for_add
                            {
                                return;
                            }
                            let input = cx.new(browser_input::tag_input);
                            let focus = input.read(cx).focus_handle().clone();
                            view.browser.layout.mini_tag_input =
                                Some((targets_for_add.clone(), input));
                            view.browser.layout.mini_tag_error = None;
                            focus.focus(window);
                            cx.notify();
                        }),
                    )
                    .child(theme::text("add…")),
            );
        }
        if let Some(ref err) = self.browser.layout.mini_tag_error {
            chips = chips.child(
                browser_caption(err)
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Primary))),
            );
        }

        browser_divider(active_theme)
            .h(px(mini_height + 24.0))
            .flex_shrink_0()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .border_t_1()
            .debug_selector(|| "browser-selection-preview".to_owned())
            .child(
                browser_divider(active_theme)
                    .relative()
                    .h(px(mini_height))
                    .flex_shrink_0()
                    .min_w_0()
                    .px_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(resize_handle)
                    .child(browser_caption("tags:").whitespace_nowrap().flex_shrink_0())
                    .child(chips)
                    .child(self.browser_icon(
                        "⋯",
                        "show or hide tag editor",
                        |view, _, cx| {
                            view.browser.layout.editor_visible =
                                !view.browser.layout.editor_visible;
                            cx.notify();
                        },
                        cx,
                    )),
            )
            .child(self.browser_audition_row(audition_gain, cx))
    }
}
