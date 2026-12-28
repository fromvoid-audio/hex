//! Inner browser sidebar layout, query bar, results list, and footer assembly.
use super::super::*;

impl EditorView {
    pub(in crate::editor::browser) fn browser_content_view(
        &mut self,
        audition_gain: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        self.browser.scrollbar.begin_render();
        self.browser.library_targets.clear();
        if !self.browser.open {
            let rail = div()
                .w(px(COLLAPSED_WIDTH))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .items_center()
                .pt_1()
                .gap_1()
                .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
                .child(self.browser_icon(
                    crate::editor::transport::BROWSER_TOGGLE_GLYPH,
                    shortcut!("open browser · ", cmd, "+alt+b"),
                    |view, _, cx| {
                        view.browser.results_focused = false;
                        view.browser.open = true;
                        cx.notify();
                    },
                    cx,
                ));
            return rail;
        }

        if let Some((source, _)) = &self.browser.layout.collection_rename_input
            && self.browser.layout.collection_name_index(source).is_none()
        {
            self.browser.layout.collection_rename_input = None;
        }
        self.reconcile_browser_source(cx);
        self.reconcile_browser_tree_requests(cx);
        self.restore_browser_history_position(cx);
        let path = self.browser.directory.clone();
        let folder_dialog = self.browser_folder_button(cx);
        let control = self.browser_random_button(cx);
        let folder_dialog = div()
            .flex()
            .items_center()
            .gap_1()
            .child(folder_dialog)
            .child(control);
        let section = self.browser.section.clone();
        let needs_device_catalog = matches!(
            section,
            BrowserSection::All | BrowserSection::Instruments | BrowserSection::Collection(_)
        ) || self
            .browser
            .layout
            .collections
            .iter()
            .any(|item| !item.devices.is_empty());
        if needs_device_catalog && self.browser.device_catalog.is_none() {
            let selection = self.browser_selected_item(cx);
            let catalog = (|| {
                let mut entries = Vec::new();
                for class in [
                    hex_engine::NativeDeviceClass::Instrument,
                    hex_engine::NativeDeviceClass::Effect,
                    hex_engine::NativeDeviceClass::MidiProcessor,
                ] {
                    entries.extend(
                        hex_engine::native_device_catalog_for_class(class)
                            .map_err(|error| {
                                hex_session::service::text::lowercase_outside_verbatim(
                                    &error.to_string(),
                                )
                            })?
                            .into_iter()
                            .map(|entry| (class, entry)),
                    );
                }
                Ok(entries)
            })();
            self.browser.device_catalog = Some(catalog);
            if selection.is_some() {
                self.restore_browser_selection(selection, cx);
            }
        }
        let entries = self.browser_visible_entries(cx);
        let devices = if matches!(
            section,
            BrowserSection::All | BrowserSection::Instruments | BrowserSection::Collection(_)
        ) {
            self.browser_visible_devices(cx)
        } else {
            Vec::new()
        };
        let project_samples = if section == BrowserSection::ProjectSamples {
            self.browser_project_samples(cx)
        } else {
            None
        };
        let file_count = project_samples
            .as_ref()
            .map_or(entries.len(), |list| list.rows.len());
        let device_count = devices.len();
        let plugins = self.browser_visible_plugins(cx);
        let plugin_groups =
            (section == BrowserSection::Plugins).then(|| plugins::PluginGroups::new(&plugins));
        let children = self.saved_rows(&entries);
        let row_count = file_count
            + children.len()
            + device_count
            + plugins.len()
            + plugin_groups
                .as_ref()
                .map_or(0, plugins::PluginGroups::heading_count);
        let positions = BrowserRows::new(
            file_count,
            device_count,
            plugins.len(),
            self.browser_devices_first(cx),
        );
        let rows = uniform_list(
            "library-browser-entries",
            row_count,
            cx.processor(move |view, range: std::ops::Range<usize>, window, cx| {
                range
                    .filter_map(|index| {
                        if children.contains(&index) {
                            return view.saved_track_row(index - children.start, cx);
                        }
                        let index = if index >= children.end {
                            index - children.len()
                        } else {
                            index
                        };
                        if let Some(groups) = &plugin_groups {
                            match groups.line(index)? {
                                plugins::PluginLine::Heading(group, _) => {
                                    Some(Self::browser_plugin_heading(active_theme, group))
                                }
                                plugins::PluginLine::Plugin(logical) => plugins
                                    .get(logical)
                                    .cloned()
                                    .map(|row| view.browser_plugin_row(logical, row, cx)),
                            }
                        } else if positions.files.contains(&index) {
                            if let Some(list) = &project_samples {
                                list.rows.get(index - positions.files.start).map(|row| {
                                    view.browser_project_sample_row(index, list, row, cx)
                                })
                            } else {
                                entries
                                    .get(index - positions.files.start)
                                    .cloned()
                                    .map(|entry| view.accessible_file_row(index, entry, window, cx))
                            }
                        } else if positions.devices.contains(&index) {
                            devices.get(index - positions.devices.start).cloned().map(
                                |(class, entry)| view.browser_device_row(index, class, entry, cx),
                            )
                        } else {
                            plugins
                                .get(index.checked_sub(positions.plugins.start)?)
                                .cloned()
                                .map(|row| view.browser_plugin_row(index, row, cx))
                        }
                    })
                    .collect()
            }),
        )
        .h_full()
        .min_h_0()
        .w_full()
        .track_scroll(self.browser.scroll.clone());

        let bounds = window.bounds();
        let pane_width =
            self.clamped_browser_width(self.browser.width, f32::from(bounds.size.width));
        let mut panel = div()
            .w(px(pane_width))
            .flex_shrink_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(active_theme.color(theme::PaletteRole::Surface)));
        let toolbar = self.browser_toolbar(cx);
        if section == BrowserSection::Samples {
            panel = panel.child(self.sample_filters(cx));
        }
        if matches!(
            section,
            BrowserSection::All | BrowserSection::Projects | BrowserSection::Place(_)
        ) {
            panel =
                panel.child(
                    div()
                        .h(px(24.0))
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                        .px_1()
                        .flex()
                        .items_center()
                        .gap_1()
                        .debug_selector(|| "browser-folder-context".into())
                        .when(self.current_folder_target().is_some(), |header| {
                            header.on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                                    view.open_current_folder_menu(event, window, cx);
                                }),
                            )
                        })
                        .child(div().flex_1().min_w_0().overflow_hidden().text_xs().child(
                            theme::text(if section == BrowserSection::All {
                                std::borrow::Cow::Borrowed("all folders")
                            } else if let Some(name) =
                                path.file_name().and_then(|name| name.to_str())
                            {
                                std::borrow::Cow::Owned(hex_session::service::text::verbatim(name))
                            } else {
                                std::borrow::Cow::Borrowed("folder")
                            }),
                        ))
                        .when(self.current_folder_target().is_some(), |header| {
                            header.child(
                                self.browser_icon(
                                    "+",
                                    "new folder",
                                    |view, window, cx| {
                                        if let Some(path) = view.current_folder_target() {
                                            view.begin_new_folder(path.to_owned(), window, cx);
                                        }
                                    },
                                    cx,
                                )
                                .id("browser-new-folder")
                                .debug_selector(|| "browser-new-folder".into()),
                            )
                        })
                        .child(folder_dialog),
                );
        }
        if section != BrowserSection::Modulators {
            panel = panel
                .child(self.browser_tag_selector(cx))
                .children(self.new_entry_row(cx));
        }
        if section == BrowserSection::All {
            if self.browser.error_permission_denied {
                panel = panel.child(self.browser_folder_permission_card(&path, cx));
            } else {
                let notice = self
                    .browser
                    .error
                    .clone()
                    .or_else(|| {
                        self.browser
                            .device_catalog
                            .as_ref()
                            .and_then(|catalog| catalog.as_ref().err())
                            .map(|error| format!("device catalog unavailable · {error}"))
                    })
                    .or_else(|| self.browser.loading.then(|| "scanning folder…".into()));
                if let Some(notice) = notice {
                    panel = panel.child(
                        div()
                            .px_1()
                            .text_xs()
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                            .child(theme::text(notice)),
                    );
                }
            }
        }
        match section {
            BrowserSection::Modulators => {
                let query = self.browser.search.read(cx).text().trim().to_lowercase();
                panel = panel.child(self.browser_modulators(&query, cx));
            }
            BrowserSection::Plugins => {
                let controls = self.plugin_controls(cx);
                panel = panel
                    .child(controls)
                    .child(self.browser_results(rows, row_count, cx));
            }
            BrowserSection::Collection(index) => {
                let (col_name, available, missing) = self
                    .browser
                    .layout
                    .collection_name(index)
                    .map(|name| {
                        let (avail, miss) = self.collection_item_counts(index);
                        (name.to_owned(), avail, miss)
                    })
                    .unwrap_or_else(|| ("collection".to_owned(), 0, 0));
                let summary = layout::collection_summary(&col_name, available, missing);
                panel = panel.child(
                    div()
                        .h(px(20.0))
                        .flex_shrink_0()
                        .px_2()
                        .flex()
                        .items_center()
                        .text_xs()
                        .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                        .debug_selector(|| "browser-collection-summary".to_owned())
                        .child(theme::text(summary)),
                );
                if row_count == 0 {
                    let query_non_empty = !self.browser.search.read(cx).text().is_empty()
                        || self.browser.samples.has_active_filters();
                    let empty_text = if missing > 0 && available == 0 {
                        format!(
                            "no available items · {missing} missing from library · relocate folder"
                        )
                    } else if query_non_empty {
                        format!("no matching items in {col_name}")
                    } else {
                        format!("no items in {col_name} · drag samples or devices here")
                    };
                    panel = panel.child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .px_2()
                            .pt_2()
                            .text_xs()
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                            .debug_selector(|| "browser-collection-empty".to_owned())
                            .child(theme::text(empty_text)),
                    );
                } else {
                    panel = panel.child(self.browser_results(rows, row_count, cx));
                }
            }
            BrowserSection::Instruments => {
                let filters: [(Option<hex_engine::NativeDeviceClass>, &str, &str); 4] = [
                    (None, "all", "browser-device-filter-all"),
                    (
                        Some(hex_engine::NativeDeviceClass::Instrument),
                        "instruments",
                        "browser-device-filter-instruments",
                    ),
                    (
                        Some(hex_engine::NativeDeviceClass::Effect),
                        "effects",
                        "browser-device-filter-effects",
                    ),
                    (
                        Some(hex_engine::NativeDeviceClass::MidiProcessor),
                        "midi",
                        "browser-device-filter-midi",
                    ),
                ];
                let mut filter_bar = div()
                    .flex()
                    .flex_wrap()
                    .flex_shrink_0()
                    .px_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                    .debug_selector(|| "browser-device-class-filters".to_owned());
                for (index, (class_filter, label, selector)) in filters.into_iter().enumerate() {
                    let active = self.browser.device_class_filter == class_filter;
                    filter_bar = filter_bar.child(
                        div()
                            .id(("browser-device-class-filter", index))
                            .debug_selector(move || selector.to_owned())
                            .h(px(22.0))
                            .px_1()
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(active_theme.color(if active {
                                theme::PaletteRole::Secondary
                            } else {
                                theme::PaletteRole::Muted
                            })))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |view, _, _, cx| {
                                    view.browser.device_class_filter = class_filter;
                                    view.browser.selected_index = 0;
                                    view.browser.selected_indices.clear();
                                    cx.notify();
                                }),
                            )
                            .child(theme::text(label)),
                    );
                }
                panel = panel.child(filter_bar);
                let catalog_error = self
                    .browser
                    .device_catalog
                    .as_ref()
                    .and_then(|catalog| catalog.as_ref().err())
                    .cloned();
                match catalog_error {
                    None => {
                        if row_count == 0 {
                            panel = panel.child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .px_2()
                                    .pt_2()
                                    .text_xs()
                                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                                    .child(theme::text("no matching devices")),
                            );
                        } else {
                            panel = panel.child(self.browser_results(rows, row_count, cx));
                        }
                    }
                    Some(error) => {
                        panel = panel.child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .px_2()
                                .pt_2()
                                .text_xs()
                                .text_color(rgb(active_theme.color(theme::PaletteRole::Primary)))
                                .child(theme::text(format!(
                                    "device catalog unavailable · {error}"
                                ))),
                        );
                    }
                }
            }
            BrowserSection::Samples => {
                if row_count == 0 {
                    let empty = if !self.browser.samples.permission_denied_roots.is_empty() {
                        "grant folder access above or add another folder"
                    } else {
                        "no matching samples · add a folder or change filters"
                    };
                    panel = panel.child(
                        div()
                            .flex_1()
                            .px_2()
                            .pt_2()
                            .text_xs()
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                            .child(theme::text(empty)),
                    );
                } else {
                    panel = panel.child(self.browser_results(rows, row_count, cx));
                }
            }
            _ if row_count == 0
                && self.browser.loading
                && (matches!(self.browser.section, BrowserSection::Place(_))
                    || self
                        .browser
                        .listing
                        .as_ref()
                        .is_none_or(|listing| listing.directory != path)) =>
            {
                panel = panel.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .px_2()
                        .pt_2()
                        .text_xs()
                        .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                        .child(theme::text("scanning folder…")),
                );
            }
            _ if row_count == 0 && self.browser.error.is_some() => {
                if self.browser.error_permission_denied {
                    panel = panel.child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .pt_1()
                            .child(self.browser_folder_permission_card(&path, cx)),
                    );
                } else {
                    let error = self.browser.error.clone().unwrap_or_default();
                    panel = panel.child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .px_2()
                            .pt_2()
                            .text_xs()
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Primary)))
                            .child(theme::text(error)),
                    );
                }
            }
            _ if row_count == 0 && self.browser.file_name.is_some() => {}
            _ if row_count == 0 => {
                let empty = if self
                    .browser
                    .listing
                    .as_ref()
                    .is_some_and(|listing| listing.truncated)
                {
                    "no matching items in first 2048 entries"
                } else {
                    "no matching items"
                };
                panel = panel.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .px_2()
                        .pt_2()
                        .text_xs()
                        .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                        .child(theme::text(empty)),
                );
            }
            _ => {
                panel = panel.child(self.browser_results(rows, row_count, cx));
                if self
                    .browser
                    .listing
                    .as_ref()
                    .is_some_and(|listing| listing.truncated)
                {
                    panel = panel.child(
                        div()
                            .h(px(18.0))
                            .flex_shrink_0()
                            .px_1()
                            .text_xs()
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                            .child(theme::text("listing capped · open a smaller folder")),
                    );
                }
            }
        }

        if let Some(status) = self.browser.tree.status.clone() {
            panel = panel.child(
                div()
                    .h(px(18.0))
                    .flex_shrink_0()
                    .px_1()
                    .overflow_hidden()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(status)),
            );
        }
        let preview = (section != BrowserSection::Modulators)
            .then(|| self.browser_selection_preview(audition_gain, cx));
        let sidebar = self.browser_sidebar(pane_width, cx);
        let editor = self.browser_tag_editor(pane_width, cx);
        let editor_width = self.browser.layout.editor_width(pane_width);
        panel = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child({
                let files = panel
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .id("browser-files")
                    .debug_selector(|| "browser-files".into())
                    .when(self.current_folder_target().is_some(), |files| {
                        files.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|view, event: &MouseDownEvent, window, cx| {
                                view.open_current_folder_menu(event, window, cx);
                            }),
                        )
                    });
                if let BrowserSection::Place(place) = &self.browser.section
                    && !self.browser_place_unavailable()
                    && !self.browser_place_missing(place)
                {
                    if self.device_panel.active_native_drag.is_some() {
                        self.file_drop_target(files, self.browser.directory.clone(), cx)
                    } else {
                        self.library_drop_target(files, self.browser.directory.clone(), cx)
                    }
                } else if self.browser.section == BrowserSection::Instruments {
                    self.library_drop_target(files, self.library_folder(), cx)
                } else {
                    files
                }
            })
            .children(preview);
        // The rail belongs to the fixed base column. The optional editor is a
        // sibling of that WHOLE column, so neither opening control can move.
        panel = div()
            .w(px(pane_width + editor_width))
            .flex_shrink_0()
            .min_h_0()
            .flex()
            .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
            .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
            .child(
                div()
                    .w(px(pane_width))
                    .flex_shrink_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(toolbar)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .child(sidebar)
                            .child(self.browser_sidebar_resize(pane_width, cx))
                            .child(panel),
                    ),
            )
            .children(editor);

        div()
            .track_focus(&self.browser.results_focus)
            .on_action(cx.listener(
                |view, _: &crate::editor::BrowserRenameSelected, window, cx| {
                    if view.browser.results_focused
                        && let Some(entry) = view.browser_selected_entry(cx)
                    {
                        view.begin_file_rename(&entry, window, cx);
                    }
                },
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    // Only explicit text entry keeps editing focus. Descendant text
                    // inputs stop this local bubble; no global pointer interception.
                    if view.browser.open {
                        view.browser.results_focus.focus(window);
                    } else {
                        view.focus.focus(window);
                    }
                    window.prevent_default();
                    cx.notify();
                }),
            )
            .flex()
            .min_h_0()
            .flex_shrink_0()
            .child(panel)
    }
}
