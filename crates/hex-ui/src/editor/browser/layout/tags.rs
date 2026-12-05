//! Browser tag filter selector and sample tag editor drawer.
use super::*;

impl EditorView {
    pub(in crate::editor::browser) fn browser_tag_selector(&self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let mut tags = div()
            .id("browser-tag-selector")
            .max_h(px(180.0))
            .flex_shrink_0()
            .min_h_0()
            .overflow_y_scroll()
            .debug_selector(|| "browser-tag-selector".to_owned());
        if !self.browser.layout.tags_visible {
            return div();
        }
        let active_count = self.browser.samples.active_tag_count();
        if active_count > 0 {
            let matching = self.browser_visible_entries(cx).len();
            tags = tags.child(
                div()
                    .px_2()
                    .py(px(2.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .border_b_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                    .child(
                        browser_caption(format!("{active_count} active · {matching} matching"))
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Muted))),
                    )
                    .child(
                        div()
                            .id("browser-tag-clear")
                            .debug_selector(|| "browser-tag-clear".to_owned())
                            .cursor_pointer()
                            .px_1()
                            .rounded(px(2.0))
                            .bg(rgb(active_theme.color(theme::PaletteRole::Raised)))
                            .hover(move |s| {
                                s.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                            })
                            .text_xs()
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    view.browser.samples.clear_active_tags();
                                    view.browser.random_context_sample = None;
                                    view.browser.selected_index = 0;
                                    cx.notify();
                                }),
                            )
                            .child(theme::text("clear")),
                    ),
            );
        }
        for (index, (name, values)) in TAG_GROUPS.into_iter().enumerate() {
            let open = self.browser.layout.group_open[index];
            let selected_in_group = self.browser.samples.group_tag_count(index);
            let heading = if selected_in_group > 0 {
                format!(
                    "{name} ({selected_in_group}) {}",
                    if open { "▾" } else { "▸" }
                )
            } else {
                format!("{name} {}", if open { "▾" } else { "▸" })
            };
            let mut group = browser_divider(active_theme).child(
                div()
                    .id(("browser-tag-group", index))
                    .debug_selector(move || format!("browser-tag-group-{index}"))
                    .cursor_pointer()
                    .px_2()
                    .py(px(2.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, cx| {
                            view.browser.layout.group_open[index] =
                                !view.browser.layout.group_open[index];
                            cx.notify();
                        }),
                    )
                    .child(browser_caption(heading)),
            );
            if open {
                group = group.child(div().px_2().pb_1().flex().flex_wrap().gap_1().children(
                    values.iter().enumerate().map(|(value_idx, &value)| {
                        let active = self.browser.samples.is_group_tag_active(index, value);
                        let chip_bg = if active {
                            active_theme.color(theme::PaletteRole::Secondary)
                        } else {
                            active_theme.color(theme::PaletteRole::Background)
                        };
                        let chip_ink = if active {
                            theme::readable_text(
                                chip_bg,
                                active_theme.color(theme::PaletteRole::Background),
                            )
                        } else {
                            active_theme.color(theme::PaletteRole::Text)
                        };
                        div()
                            .id(("browser-tag-chip", index * 32 + value_idx))
                            .debug_selector(move || format!("browser-tag-chip-{index}-{value}"))
                            .cursor_pointer()
                            .px_1()
                            .py(px(1.0))
                            .rounded(px(2.0))
                            .border_1()
                            .border_color(rgb(active_theme.color(if active {
                                theme::PaletteRole::Secondary
                            } else {
                                theme::PaletteRole::Border
                            })))
                            .bg(rgb(chip_bg))
                            .text_xs()
                            .text_color(rgb(chip_ink))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |view, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    view.browser.samples.toggle_group_tag(index, value);
                                    view.browser.random_context_sample = None;
                                    view.browser.selected_index = 0;
                                    cx.notify();
                                }),
                            )
                            .child(theme::text(value))
                    }),
                ));
            }
            tags = tags.child(group);
        }
        div().child(tags)
    }

    pub(super) fn browser_tag_target_sample(&self, cx: &App) -> Option<PathBuf> {
        if self.browser.section == BrowserSection::Instruments {
            return None;
        }
        self.browser_selected_sample(cx)
    }

    pub(super) fn current_tag_sample<'a>(
        &self,
        painted: Option<&'a std::path::Path>,
        cx: &App,
    ) -> Option<&'a std::path::Path> {
        painted.filter(|path| self.browser_tag_target_sample(cx).as_deref() == Some(*path))
    }

    fn browser_collection_assignment_target(&self, cx: &App) -> Option<BrowserItemKey> {
        if let Some(path) = self.browser_tag_target_sample(cx) {
            return Some(BrowserItemKey::Entry(path, EntryKind::WaveAudio));
        }
        self.browser_selected_item(cx).filter(|item| {
            matches!(
                item,
                BrowserItemKey::Device(..)
                    | BrowserItemKey::Plugin(_, hex_plugin_catalog::RowClass::Vst3(_))
            )
        })
    }

    pub(in crate::editor::browser) fn browser_tag_editor(
        &self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.browser.layout.editor_visible {
            return None;
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let target = self.browser_collection_assignment_target(cx).map(Rc::new);
        let target_path = match target.as_deref() {
            Some(BrowserItemKey::Entry(path, EntryKind::WaveAudio)) => Some(path),
            _ => None,
        };
        let assigned_tags: std::collections::BTreeSet<String> = target_path
            .and_then(|path| self.browser.samples.catalog.tags_for(path))
            .cloned()
            .unwrap_or_default();
        let header_status = if target_path.is_some() {
            format!("{} assigned", assigned_tags.len())
        } else {
            "select a sample to edit tags".into()
        };
        let mut editor = div()
            .id("browser-tag-editor")
            .w(px(self.browser.layout.editor_width(width)))
            .flex_shrink_0()
            .min_h_0()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .debug_selector(|| "browser-tag-editor".to_owned())
            .child(
                div()
                    .h(px(26.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                    .child(browser_caption("tag editor").px_1().flex_1())
                    .child(self.browser_icon(
                        "⊗",
                        "close tag editor",
                        |view, _, cx| {
                            view.browser.layout.editor_visible = false;
                            cx.notify();
                        },
                        cx,
                    )),
            )
            .child(browser_heading(active_theme, &header_status))
            .child(
                browser_caption(if self.browser.results_focused {
                    self.browser_selected_label(cx)
                } else {
                    "no item selected".into()
                })
                .px_2()
                .overflow_hidden()
                .text_ellipsis(),
            );
        let mut groups = div()
            .id("browser-tag-editor-groups")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        if !self.browser.layout.collections.is_empty() {
            let mut col_section =
                browser_divider(active_theme).child(browser_heading(active_theme, "collections"));
            for (idx, item) in self
                .browser
                .layout
                .collections
                .iter()
                .enumerate()
                .filter(|(_, item)| item.enabled)
                .take(MAX_EDITABLE_COLLECTIONS)
            {
                let destination = item.target(idx);
                let col_name = &destination.name;
                let col_color = item.color;
                let assigned = match target.as_deref() {
                    Some(BrowserItemKey::Entry(path, EntryKind::WaveAudio)) => self
                        .browser
                        .samples
                        .catalog
                        .collection_members(col_name)
                        .is_some_and(|members| members.contains(path)),
                    Some(BrowserItemKey::Device(class, id)) => collection_device_key(*class, *id)
                        .is_some_and(|key| item.devices.contains(&key)),
                    Some(BrowserItemKey::Plugin(
                        module,
                        hex_plugin_catalog::RowClass::Vst3(cid),
                    )) => item
                        .plugins
                        .iter()
                        .any(|saved| &saved.module == module && &saved.cid == cid),
                    _ => false,
                };
                let painted_target = target.clone();
                let enabled = painted_target.is_some();
                let label = format!("{} {col_name}", if assigned { "☑" } else { "☐" });
                col_section = col_section.child(
                    div()
                        .id(("browser-collection-assign", idx))
                        .debug_selector(move || format!("browser-collection-assign-{idx}"))
                        .px_2()
                        .py(px(2.0))
                        .flex()
                        .items_center()
                        .gap_1()
                        .when(enabled, |row| {
                            row.cursor_pointer().hover(move |s| {
                                s.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                            })
                        })
                        .text_xs()
                        .text_color(rgb(active_theme.color(if assigned {
                            theme::PaletteRole::Secondary
                        } else if enabled {
                            theme::PaletteRole::Text
                        } else {
                            theme::PaletteRole::Muted
                        })))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                if view
                                    .browser
                                    .layout
                                    .collection_at_target(&destination)
                                    .is_none_or(|item| !item.enabled)
                                {
                                    return;
                                }
                                let current = view.browser_collection_assignment_target(cx);
                                if current.as_ref() != painted_target.as_deref() {
                                    return;
                                }
                                let outcome = match current {
                                    Some(BrowserItemKey::Entry(path, EntryKind::WaveAudio)) => {
                                        view.toggle_sample_collection(&path, &destination.name, cx)
                                    }
                                    Some(BrowserItemKey::Device(class, id)) => {
                                        view.toggle_device_collection(class, id, idx, cx)
                                    }
                                    Some(BrowserItemKey::Plugin(
                                        module,
                                        hex_plugin_catalog::RowClass::Vst3(cid),
                                    )) => view.toggle_plugin_collection(module, cid, idx, cx),
                                    _ => return,
                                };
                                if let Err(err) = outcome {
                                    view.browser.layout.mini_tag_error = Some(err.into());
                                }
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .size(px(6.0))
                                .flex_shrink_0()
                                .bg(rgb(theme::element_colors(active_theme, col_color).accent)),
                        )
                        .child(theme::text(label)),
                );
            }
            if let Some(input) = self.browser.layout.collection_add_input.clone() {
                let input_for_keys = input.clone();
                col_section = col_section.child(
                    div()
                        .id("browser-collection-add-input")
                        .debug_selector(|| "browser-collection-add-input".to_owned())
                        .px_2()
                        .py(px(2.0))
                        .on_key_down(cx.listener(
                            move |view, event: &gpui::KeyDownEvent, window, cx| {
                                if event.keystroke.modifiers.modified() {
                                    return;
                                }
                                match event.keystroke.key.as_str() {
                                    "enter" => {
                                        let raw = input_for_keys.read(cx).text().to_owned();
                                        match view.create_browser_collection(
                                            &raw,
                                            hex_project::ElementColor::Amber,
                                            cx,
                                        ) {
                                            Ok(_) => {
                                                view.browser.layout.mini_tag_error = None;
                                                view.browser.layout.collection_add_input = None;
                                                view.browser.results_focus.focus(window);
                                            }
                                            Err(err) => {
                                                view.browser.layout.mini_tag_error =
                                                    Some(err.into());
                                            }
                                        }
                                        cx.stop_propagation();
                                        cx.notify();
                                    }
                                    "escape" => {
                                        view.browser.layout.collection_add_input = None;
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
            } else if self.browser.layout.collections.len() < MAX_EDITABLE_COLLECTIONS {
                col_section = col_section.child(
                    div()
                        .id("browser-collection-add")
                        .debug_selector(|| "browser-collection-add".to_owned())
                        .px_2()
                        .py(px(2.0))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|view, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                let input =
                                    cx.new(|cx| browser_input::collection_name_input(None, cx));
                                let focus = input.read(cx).focus_handle().clone();
                                view.browser.layout.collection_add_input = Some(input);
                                focus.focus(window);
                                cx.notify();
                            }),
                        )
                        .child(theme::text("+ new collection…")),
                );
            }
            groups = groups.child(col_section);
        }
        for (group_idx, (name, values)) in TAG_GROUPS.into_iter().enumerate() {
            let open = self.browser.layout.editor_group_open[group_idx];
            let mut section = browser_divider(active_theme).child(
                div()
                    .id(("browser-tag-editor-group", group_idx))
                    .cursor_pointer()
                    .px_2()
                    .py(px(2.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, cx| {
                            view.browser.layout.editor_group_open[group_idx] =
                                !view.browser.layout.editor_group_open[group_idx];
                            cx.notify();
                        }),
                    )
                    .child(browser_caption(format!(
                        "{name} {}",
                        if open { "▾" } else { "▸" }
                    ))),
            );
            if open {
                for (val_idx, &value) in values.iter().enumerate() {
                    let checked = assigned_tags.contains(value);
                    let path_for_click = target_path.cloned();
                    let label = format!("{} {value}", if checked { "☑" } else { "☐" });
                    let enabled = path_for_click.is_some();
                    section = section.child(
                        div()
                            .id(("browser-tag-editor-row", group_idx * 32 + val_idx))
                            .debug_selector(move || {
                                format!("browser-tag-editor-toggle-{group_idx}-{value}")
                            })
                            .px_2()
                            .py(px(2.0))
                            .when(enabled, |row| {
                                row.cursor_pointer().hover(move |s| {
                                    s.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                                })
                            })
                            .text_xs()
                            .text_color(rgb(active_theme.color(if checked {
                                theme::PaletteRole::Secondary
                            } else if enabled {
                                theme::PaletteRole::Text
                            } else {
                                theme::PaletteRole::Muted
                            })))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |view, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    if let Some(path) =
                                        view.current_tag_sample(path_for_click.as_deref(), cx)
                                        && let Err(err) = view.toggle_sample_tag(path, value, cx)
                                    {
                                        view.browser.layout.mini_tag_error = Some(err.into());
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(theme::text(label)),
                    );
                }
            }
            groups = groups.child(section);
        }
        // Custom tags not covered by preset groups.
        static PRESET_TAGS: std::sync::LazyLock<std::collections::BTreeSet<&str>> =
            std::sync::LazyLock::new(|| {
                TAG_GROUPS
                    .iter()
                    .flat_map(|(_, tags)| tags.iter().copied())
                    .collect()
            });
        let mut custom_tags = self
            .browser
            .samples
            .tag_names()
            .iter()
            .filter(|tag| !PRESET_TAGS.contains(tag.as_str()))
            .peekable();
        if custom_tags.peek().is_some() {
            let mut custom =
                browser_divider(active_theme).child(browser_heading(active_theme, "custom"));
            for (idx, tag) in custom_tags.cloned().enumerate() {
                let checked = assigned_tags.contains(&tag);
                let path_for_click = target_path.cloned();
                let label = format!("{} {tag}", if checked { "☑" } else { "☐" });
                let tag_click = tag.clone();
                custom = custom.child(
                    div()
                        .id(("browser-tag-editor-custom", idx))
                        .debug_selector(move || format!("browser-tag-editor-custom-{tag}"))
                        .px_2()
                        .py(px(2.0))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(active_theme.color(if checked {
                            theme::PaletteRole::Secondary
                        } else {
                            theme::PaletteRole::Text
                        })))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                if let Some(path) =
                                    view.current_tag_sample(path_for_click.as_deref(), cx)
                                    && let Err(err) = view.toggle_sample_tag(path, &tag_click, cx)
                                {
                                    view.browser.layout.mini_tag_error = Some(err.into());
                                }
                                cx.notify();
                            }),
                        )
                        .child(theme::text(label)),
                );
            }
            groups = groups.child(custom);
        }
        editor = editor.child(groups);
        Some(div().flex().flex_shrink_0().min_h_0().child(editor))
    }
}
