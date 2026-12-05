//! Browser collection management, sample filter strip, and folder permission cards.
use super::*;

impl EditorView {
    /// Returns `(available, missing)` counts across samples, native devices,
    /// and scanned VST3 plugins in the collection at `index`.
    pub(in crate::editor::browser) fn collection_item_counts(
        &self,
        index: usize,
    ) -> (usize, usize) {
        let Some(item) = self.browser.layout.collections.get(index) else {
            return (0, 0);
        };
        let (sample_avail, sample_miss) = self.browser.samples.collection_counts(&item.name);
        let (device_avail, device_miss) = if item.devices.is_empty() {
            (0, 0)
        } else if let Some(Ok(catalog)) = self.browser.device_catalog.as_ref() {
            let avail = layout::available_collection_devices(&item.devices, catalog);
            (avail, item.devices.len().saturating_sub(avail))
        } else {
            (0, item.devices.len())
        };
        let plugin_avail = self
            .browser
            .plugins
            .available_collection_plugins(&item.plugins);
        let plugin_miss = item.plugins.len() - plugin_avail;
        (
            sample_avail + device_avail + plugin_avail,
            sample_miss + device_miss + plugin_miss,
        )
    }

    pub(in crate::editor::browser) fn create_browser_collection(
        &mut self,
        name: &str,
        color: hex_project::ElementColor,
        cx: &mut Context<Self>,
    ) -> Result<usize, &'static str> {
        self.require_sample_catalog(cx)?;
        let normalized = name.trim().to_lowercase();
        if normalized.is_empty()
            || normalized.len() > hex_preferences::MAX_COLLECTION_NAME_BYTES
            || normalized.chars().any(char::is_control)
        {
            return Err("invalid collection name");
        }
        if self
            .browser
            .layout
            .collections
            .iter()
            .any(|item| item.name.as_ref() == normalized)
        {
            return Err("collection already exists");
        }
        if self.browser.layout.collections.len() >= layout::MAX_EDITABLE_COLLECTIONS {
            return Err("maximum of 8 collections reached");
        }
        self.browser
            .samples
            .catalog_mut()
            .create_collection(&normalized)?;
        self.browser
            .layout
            .collections
            .push(layout::CollectionItem {
                name: normalized.into(),
                color,
                enabled: true,
                devices: Vec::new(),
                plugins: Arc::default(),
            });
        let index = self.browser.layout.collections.len() - 1;
        self.browser.samples.invalidate_visible();
        self.persist_sample_catalog(cx);
        self.sync_sidebar_preferences_and_save(cx);
        Ok(index)
    }

    pub(in crate::editor::browser) fn set_browser_collection_enabled(
        &mut self,
        index: usize,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(item) = self.browser.layout.collections.get_mut(index) else {
            return false;
        };
        if item.enabled == enabled {
            return false;
        }
        item.enabled = enabled;
        self.reconcile_browser_source_visibility(cx);
        self.sync_sidebar_preferences_and_save(cx);
        true
    }

    pub(in crate::editor::browser) fn rename_browser_collection(
        &mut self,
        index: usize,
        new_name: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        self.require_sample_catalog(cx)?;
        let Some(current) = self.browser.layout.collections.get(index) else {
            return Err("collection not found");
        };
        let old_name = current.name.clone();
        let normalized = new_name.trim().to_lowercase();
        if normalized.is_empty()
            || normalized.len() > hex_preferences::MAX_COLLECTION_NAME_BYTES
            || normalized.chars().any(char::is_control)
        {
            return Err("invalid collection name");
        }
        if normalized == old_name.as_ref() {
            return Ok(());
        }
        if self
            .browser
            .layout
            .collections
            .iter()
            .enumerate()
            .any(|(i, item)| i != index && item.name.as_ref() == normalized)
        {
            return Err("collection already exists");
        }
        if self
            .browser
            .samples
            .catalog
            .collection_members(&old_name)
            .is_some()
        {
            self.browser
                .samples
                .catalog_mut()
                .rename_collection(&old_name, &normalized)?;
        }
        if let Some(item) = self.browser.layout.collections.get_mut(index) {
            item.name = normalized.into();
        }
        self.browser.samples.invalidate_visible();
        self.persist_sample_catalog(cx);
        self.sync_sidebar_preferences_and_save(cx);
        Ok(())
    }

    pub(in crate::editor::browser) fn recolor_browser_collection(
        &mut self,
        index: usize,
        color: hex_project::ElementColor,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(item) = self.browser.layout.collections.get_mut(index) else {
            return false;
        };
        if item.color == color {
            return false;
        }
        item.color = color;
        self.sync_sidebar_preferences_and_save(cx);
        true
    }

    pub(in crate::editor::browser) fn reorder_browser_collection(
        &mut self,
        from: usize,
        to: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let len = self.browser.layout.collections.len();
        if from >= len || to >= len || from == to {
            return false;
        }
        let item = self.browser.layout.collections.remove(from);
        self.browser.layout.collections.insert(to, item);
        for section in
            std::iter::once(&mut self.browser.section).chain(self.browser.history.sections_mut())
        {
            if let BrowserSection::Collection(index) = section {
                if *index == from {
                    *index = to;
                } else if from < *index && *index <= to {
                    *index -= 1;
                } else if to <= *index && *index < from {
                    *index += 1;
                }
            }
        }
        self.sync_sidebar_preferences_and_save(cx);
        true
    }

    pub(in crate::editor::browser) fn delete_browser_collection(
        &mut self,
        index: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.require_sample_catalog(cx).is_err() {
            return false;
        }
        if index >= self.browser.layout.collections.len() {
            return false;
        }
        let deleting_active = self.browser.section == BrowserSection::Collection(index);
        if deleting_active {
            self.checkpoint_browser_history(cx);
        }
        self.browser.history.remove_collection(index);
        let removed = self.browser.layout.collections.remove(index);
        self.browser
            .samples
            .catalog_mut()
            .delete_collection(&removed.name);
        if deleting_active {
            self.cancel_browser_sample_playback();
            let fallback = self.browser.layout.first_visible_section();
            self.apply_browser_source(fallback, cx);
            self.record_browser_location(cx);
        } else if let BrowserSection::Collection(active) = &mut self.browser.section
            && *active > index
        {
            *active -= 1;
        }
        self.browser.samples.invalidate_visible();
        self.persist_sample_catalog(cx);
        self.sync_sidebar_preferences_and_save(cx);
        true
    }

    pub(in crate::editor::browser) fn sample_results_count_text(&self, cx: &App) -> String {
        let count = self.browser_visible_entries(cx).len();
        let samples = &self.browser.samples;
        let progress = samples
            .in_flight
            .then(|| samples.progress.load(Ordering::Relaxed));
        samples
            .results_mode(self.browser.search.read(cx).text())
            .count_label(count, progress)
    }

    pub(in crate::editor::browser) fn sample_filters(&self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let control = self.browser_random_button(cx);
        let mut content = div().flex().flex_col().flex_shrink_0().child(
            div()
                .h(px(23.0))
                .px_1()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                        .child(theme::text(self.sample_results_count_text(cx))),
                )
                .child(self.browser_icon(
                    "+",
                    "add sample folder",
                    |view, _, cx| {
                        view.browser.results_focused = false;
                        view.open_browser_folder(cx);
                    },
                    cx,
                ))
                .child(control),
        );
        let mut filters = div().flex().flex_wrap().px_1().gap_1();
        for (index, source) in std::iter::once(None)
            .chain(self.sample_roots().into_iter().map(Some))
            .enumerate()
        {
            let selected = source.as_ref().map_or(BrowserSection::Samples, |path| {
                BrowserSection::Place(path.clone())
            });
            let active = self.browser.section == selected;
            let label = source.as_ref().map_or_else(
                || "all folders".to_owned(),
                |path| {
                    path.file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                        .into_owned()
                },
            );
            filters = filters.child(
                div()
                    .id(("sample-source", index))
                    .max_w(px(120.0))
                    .overflow_hidden()
                    .text_ellipsis()
                    .line_clamp(1)
                    .h(px(22.0))
                    .px_1()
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
                            view.select_browser_source(selected.clone(), cx);
                            cx.notify();
                        }),
                    )
                    .child(theme::text(label)),
            );
        }
        content = content.child(filters);
        if !self.browser.samples.permission_denied_roots.is_empty() {
            let roots = &self.browser.samples.permission_denied_roots;
            let headline = if roots.len() == 1 {
                format!(
                    "folder access needed · {}",
                    permission_folder_label(&roots[0])
                )
            } else {
                format!("folder access needed · {} folders", roots.len())
            };
            content = content.child(self.browser_permission_recovery_card(
                PermissionCardSpec {
                    card_selector: "browser-sample-permission-card",
                    open_settings_id: "browser-sample-open-settings",
                    retry_id: "browser-sample-retry-access",
                    headline,
                    detail: permission_recovery_detail(),
                    retry_directory: None,
                    dismiss_id: None,
                },
                cx,
            ));
        } else if !self.browser.samples.permission_denied_subdirs.is_empty()
            && self.browser.samples.permission_denied_subdirs
                != self.browser.samples.dismissed_permission_subdirs
        {
            let count = self.browser.samples.permission_denied_subdirs.len();
            let headline = if count == 1 {
                "1 protected subfolder skipped".to_owned()
            } else {
                format!("{count} protected subfolders skipped")
            };
            content = content.child(self.browser_permission_recovery_card(
                PermissionCardSpec {
                    card_selector: "browser-sample-subdir-permission-notice",
                    open_settings_id: "browser-sample-open-settings",
                    retry_id: "browser-sample-retry-access",
                    headline,
                    detail: permission_recovery_detail(),
                    retry_directory: None,
                    dismiss_id: Some("browser-sample-dismiss-subdir-notice"),
                },
                cx,
            ));
        }
        if let Some(status) = self.browser.samples.status.as_ref() {
            content = content.child(
                div()
                    .px_1()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(status)),
            );
        }
        content
    }

    pub(in crate::editor::browser) fn open_folder_access_settings(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "macos")]
        {
            cx.open_url(MACOS_FILES_AND_FOLDERS_SETTINGS_URL);
            self.status = "opened system settings · privacy & security".into();
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.status = "check folder read permissions in your system settings".into();
        }
        cx.notify();
    }

    pub(in crate::editor::browser) fn retry_browser_folder_access(
        &mut self,
        retry_directory: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.browser.samples.dismissed_permission_subdirs.clear();
        self.refresh_sample_catalog(cx);
        if let Some(directory) = retry_directory {
            self.request_browser_scan(directory, cx);
        }
        self.status = "retrying folder access…".into();
        cx.notify();
    }

    pub(in crate::editor::browser) fn dismiss_sample_subdir_permission_notice(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        self.browser.samples.dismissed_permission_subdirs =
            self.browser.samples.permission_denied_subdirs.clone();
        cx.notify();
    }

    pub(in crate::editor::browser) fn browser_folder_permission_card(
        &self,
        directory: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> Div {
        let headline = format!(
            "folder access needed · {}",
            permission_folder_label(directory)
        );
        self.browser_permission_recovery_card(
            PermissionCardSpec {
                card_selector: "browser-folder-permission-card",
                open_settings_id: "browser-folder-open-settings",
                retry_id: "browser-folder-retry-access",
                headline,
                detail: permission_recovery_detail(),
                retry_directory: Some(directory.to_path_buf()),
                dismiss_id: None,
            },
            cx,
        )
    }

    pub(in crate::editor::browser) fn browser_permission_recovery_card(
        &self,
        spec: PermissionCardSpec,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let PermissionCardSpec {
            card_selector,
            open_settings_id,
            retry_id,
            headline,
            detail,
            retry_directory,
            dismiss_id,
        } = spec;
        let mut header = div().flex().items_center().gap_1().child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                .child(theme::text(headline)),
        );
        if let Some(dismiss_id) = dismiss_id {
            header = header.child(
                div()
                    .id(dismiss_id)
                    .debug_selector(move || dismiss_id.to_owned())
                    .w(px(16.0))
                    .h(px(16.0))
                    .rounded(px(3.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .hover(move |style| {
                        style
                            .bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                            .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| {
                            view.dismiss_sample_subdir_permission_notice(cx);
                        }),
                    )
                    .child(theme::text("×")),
            );
        }
        let mut actions = div().flex().flex_wrap().items_center().gap_1().pt_1();
        #[cfg(target_os = "macos")]
        {
            actions = actions.child(
                div()
                    .id(open_settings_id)
                    .debug_selector(move || open_settings_id.to_owned())
                    .h(px(20.0))
                    .px_2()
                    .rounded(px(3.0))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
                    .hover(move |style| {
                        style.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
                    })
                    .border_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Secondary)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| {
                            view.open_folder_access_settings(cx);
                        }),
                    )
                    .child(theme::text("open settings")),
            );
        }
        #[cfg(not(target_os = "macos"))]
        let _ = open_settings_id;
        actions = actions.child(
            div()
                .id(retry_id)
                .debug_selector(move || retry_id.to_owned())
                .h(px(20.0))
                .px_2()
                .rounded(px(3.0))
                .flex()
                .items_center()
                .cursor_pointer()
                .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
                .hover(move |style| style.bg(rgb(active_theme.color(theme::PaletteRole::Hover))))
                .border_1()
                .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                .text_xs()
                .text_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        view.retry_browser_folder_access(retry_directory.clone(), cx);
                    }),
                )
                .child(theme::text("retry")),
        );
        div()
            .debug_selector(move || card_selector.to_owned())
            .mx_1()
            .my_1()
            .p_2()
            .rounded(px(4.0))
            .bg(rgb(active_theme.color(theme::PaletteRole::Raised)))
            .border_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .flex()
            .flex_col()
            .gap_1()
            .child(header)
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(detail)),
            )
            .child(actions)
    }
}
