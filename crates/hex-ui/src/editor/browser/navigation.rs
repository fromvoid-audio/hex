//! Browser keyboard navigation, search focus, selection, visible rows, and catalog snapshots.
use super::*;

impl EditorView {
    pub(in crate::editor) fn browser_content_width(&self, window: &Window) -> f32 {
        let content = if !self.browser.open {
            COLLAPSED_WIDTH
        } else {
            let base = self
                .clamped_browser_width(self.browser.width, f32::from(window.bounds().size.width));
            base + self.browser.layout.editor_width(base)
        };
        content + 2.0 * hex_widgets::PANEL_FRAME_INSET
    }

    pub(in crate::editor) fn browser_inline_text_focused(&self, window: &Window, cx: &App) -> bool {
        self.browser
            .file_name
            .as_ref()
            .is_some_and(|draft| draft.input.read(cx).focus_handle().is_focused(window))
            || self
                .browser
                .layout
                .collection_rename_input
                .as_ref()
                .is_some_and(|(_, input)| input.read(cx).focus_handle().is_focused(window))
            || self
                .browser
                .layout
                .collection_add_input
                .as_ref()
                .is_some_and(|input| input.read(cx).focus_handle().is_focused(window))
            || self
                .browser
                .layout
                .mini_tag_input
                .as_ref()
                .is_some_and(|(_, input)| input.read(cx).focus_handle().is_focused(window))
            || self
                .browser
                .layout
                .tag_create_input
                .as_ref()
                .is_some_and(|(_, input)| input.read(cx).focus_handle().is_focused(window))
            || self
                .browser
                .layout
                .tag_rename_input
                .as_ref()
                .is_some_and(|(_, input)| input.read(cx).focus_handle().is_focused(window))
    }

    pub(in crate::editor) fn browser_key_context(&self, window: &Window, cx: &App) -> &'static str {
        if self.browser_inline_text_focused(window, cx) {
            "hex_browser_inline_edit hex_text_editing"
        } else if self
            .browser
            .search
            .read(cx)
            .focus_handle()
            .is_focused(window)
        {
            "hex_browser_search"
        } else if self.browser.results_focus.is_focused(window) {
            "hex_browser"
        } else {
            "hex_editor"
        }
    }

    pub(in crate::editor) fn search_browser(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_strict_blocking_modal() {
            return;
        }
        self.close_non_strict_overlays(window, cx);
        if self.gain_numeric_editing(cx) {
            self.cancel_gain_draft(cx);
        }
        self.cancel_project_tempo_draft(cx);
        self.cancel_sample_bpm_draft(cx);
        super::super::device_panel::finalize_or_cancel_controls(self, cx);
        if self.tracks.name.is_editing() {
            self.finish_track_name(true, window, cx);
            if self.tracks.name.is_editing() {
                self.finish_track_name(false, window, cx);
            }
        }
        if self.timeline_nav.locators.naming() {
            self.finish_locator_name(true, window, cx);
            if self.timeline_nav.locators.naming() {
                self.finish_locator_name(false, window, cx);
            }
        }
        if self.timeline_nav.sections.naming() {
            self.section_name_finish(true, window, cx);
            if self.timeline_nav.sections.naming() {
                self.section_name_finish(false, window, cx);
            }
        }
        if self.interaction.clip_name_edit.is_some() {
            self.finish_clip_name(true, window, cx);
            if self.interaction.clip_name_edit.is_some() {
                self.finish_clip_name(false, window, cx);
            }
        }
        self.browser.open = true;
        self.select_browser_source(BrowserSection::All, cx);
        self.browser.layout.reveal_all();
        self.reset_browser_results();
        self.browser.search.update(cx, |input, cx| {
            input.focus_and_select_all(window, cx);
        });
        cx.notify();
    }

    pub(in crate::editor) fn toggle_browser(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_blocking_overlay() {
            return;
        }
        self.browser.open = !self.browser.open;
        if !self.browser.open {
            self.browser.layout.sidebar_drag = None;
            self.browser.resizing = false;
            self.browser.results_focused = false;
            self.focus.focus(window);
        }
        cx.notify();
    }

    pub(in crate::editor) fn browser_previous(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_browser_selection(false, cx);
        if self.browser.results_focused {
            self.browser.results_focus.focus(window);
        }
    }

    pub(in crate::editor) fn browser_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.move_browser_selection(true, cx);
        if self.browser.results_focused {
            self.browser.results_focus.focus(window);
        }
    }

    pub(super) fn move_browser_selection(&mut self, next: bool, cx: &mut Context<Self>) {
        self.checkpoint_browser_history(cx);
        let cleared_random = self.browser.random_context_sample.take().is_some();
        let previous = (self.browser.results_focused, self.browser.selected_index);
        let count = self.browser_result_count(cx);
        let project_samples = self.browser.section == BrowserSection::ProjectSamples;
        let current = if project_samples {
            self.browser
                .project_sample_selection
                .as_ref()
                .and_then(|key| self.browser_history_index(key, cx))
        } else {
            self.browser
                .results_focused
                .then_some(self.browser.selected_index)
        };
        self.browser.selected_indices.clear();
        self.browser.selection_anchor = None;
        self.browser.selected_index = current.filter(|_| count > 0).map_or(0, |index| {
            let index = if next {
                index.saturating_add(1)
            } else {
                index.saturating_sub(1)
            };
            index.min(count - 1)
        });
        self.browser.results_focused = count > 0;
        if project_samples {
            let selection = self.browser_item_at(self.browser.selected_index, cx);
            if self.browser.project_sample_selection != selection {
                self.select_project_sample(selection, cx);
            }
        } else if cleared_random
            || previous != (self.browser.results_focused, self.browser.selected_index)
        {
            let path = self
                .browser_selected_entry(cx)
                .filter(|entry| matches!(entry.kind, EntryKind::WaveAudio | EntryKind::LibraryItem))
                .map(|entry| entry.path);
            self.browser_selection_audition(path, cx);
        }
        self.browser.scroll.scroll_to_item(
            self.browser_scroll_row(self.browser.selected_index, cx),
            gpui::ScrollStrategy::Top,
        );
        cx.notify();
    }

    pub(in crate::editor) fn browser_activate(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.checkpoint_browser_history(cx);
        if self.browser.replacement.is_some() {
            if self.browser.results_focus.is_focused(window) {
                self.commit_replacement(cx);
                cx.notify();
            }
            return;
        }
        if self.browser.section == BrowserSection::ProjectSamples {
            if let Some(BrowserItemKey::ProjectSample(generation, revision, asset)) =
                self.browser_selected_item(cx)
                && !self
                    .browser
                    .search
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            {
                self.insert_browser_project_sample(generation, revision, asset, cx);
            }
            cx.notify();
            return;
        }
        if let Some(BrowserItemKey::Plugin(module, class)) = self.browser_selected_item(cx) {
            if !self
                .browser
                .search
                .read(cx)
                .focus_handle()
                .is_focused(window)
            {
                self.activate_browser_plugin(&module, &class, cx);
            }
            cx.notify();
            return;
        }

        if self.browser.section == BrowserSection::Instruments
            && self.browser_selected_entry(cx).is_none()
        {
            let Some(BrowserItemKey::Device(class, type_id)) = self.browser_selected_item(cx)
            else {
                self.error =
                    Some("select an available browser device before pressing enter".into());
                cx.notify();
                return;
            };
            // Selection is metadata only; native defaults are constructed by Service.
            let registered = hex_engine::native_device_catalog_for_class(class)
                .is_ok_and(|entries| entries.iter().any(|entry| entry.type_id == type_id));
            let Some(state) = self.state.as_ref().filter(|_| registered) else {
                self.error = Some("selected browser device is unavailable".into());
                cx.notify();
                return;
            };
            match class {
                hex_engine::NativeDeviceClass::Instrument => {
                    let gain = match self.settings.track_defaults.captured_gain() {
                        Ok(gain) => gain,
                        Err(error) => {
                            self.error = Some(error.into());
                            cx.notify();
                            return;
                        }
                    };
                    if self.enqueue_catalog_device(Request::InsertBrowserInstrumentTrack {
                        project_generation: self.project_generation,
                        revision: state.revision,
                        class: hex_engine::NativeDeviceClass::Instrument,
                        type_id,
                        new_track_gain: Some(gain),
                        control: None,
                    }) {
                        self.reveal_session_track_proposal(None);
                    }
                }
                hex_engine::NativeDeviceClass::MidiProcessor
                | hex_engine::NativeDeviceClass::Effect => {
                    let request = self
                        .selected_track
                        .ok_or("select a track before adding a device")
                        .and_then(|track| {
                            self.browser_device_append_request(track, class, type_id, cx)
                        });
                    match request {
                        Ok(request) => {
                            if self.enqueue_catalog_device(request) {
                                self.error = None;
                                self.status = "adding device to track".into();
                            }
                        }
                        Err(reason) => self.error = Some(reason.into()),
                    }
                }
            }
            cx.notify();
            return;
        }
        // Escape clears the highlight but preserves row zero for arrow navigation.
        if !self.browser.results_focused {
            return;
        }
        if let Some(entry) = self.browser.random_context_sample.clone() {
            if !self
                .browser
                .search
                .read(cx)
                .focus_handle()
                .is_focused(window)
            {
                self.insert_browser_audio(entry.path, cx);
            }
            cx.notify();
            return;
        }
        let Some(entry) = self.browser_selected_entry(cx) else {
            if matches!(
                self.browser_selected_item(cx),
                Some(BrowserItemKey::Device(..))
            ) {
                self.status = "drag a browser device onto a track or device rail".into();
                cx.notify();
            }
            return;
        };
        if matches!(
            entry.kind,
            EntryKind::WaveAudio
                | EntryKind::DevicePreset
                | EntryKind::DevicePackage
                | EntryKind::LibraryItem
        ) && self
            .browser
            .search
            .read(cx)
            .focus_handle()
            .is_focused(window)
        {
            return;
        }
        match entry.kind {
            EntryKind::Directory => self.toggle_browser_folder(entry.path, false, cx),
            EntryKind::WaveAudio => self.insert_browser_audio(entry.path, cx),
            EntryKind::LibraryItem => self.play_browser_sample(entry.path, cx),
            EntryKind::DevicePackage => self.drop_external_paths(&[entry.path], window, cx),
            EntryKind::DevicePreset => self.load_browser_device_preset(entry.path, cx),
            EntryKind::Project => self.open_browser_project(entry.path, cx),
        }
        cx.notify();
    }

    pub(in crate::editor) fn browser_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cancel_replacement() || self.browser.remap.take().is_some() {
            cx.notify();
            return;
        }
        self.cancel_plugin_effect();
        self.cancel_first_sampler_load(None);
        self.checkpoint_browser_history(cx);
        // Audio/device owners handle Escape first. A remaining browser folder
        // drag has no model gesture; retire it before clearing the query.
        if cx.stop_active_drag(window) {
            cx.notify();
            return;
        }
        if self
            .browser
            .search
            .read(cx)
            .focus_handle()
            .is_focused(window)
            || self.browser.results_focus.is_focused(window)
        {
            self.reset_browser_results();
            self.browser.search.update(cx, |input, cx| {
                input.clear(cx);
            });
        } else {
            self.browser.results_focused = true;
        }
        cx.notify();
    }

    pub(super) fn browser_row_selected(&self, index: usize) -> bool {
        self.browser.results_focused
            && (self.browser.selected_index == index
                || self.browser.selected_indices.contains(&index))
    }

    pub(super) fn select_browser_row(&mut self, index: usize, modifiers: gpui::Modifiers) {
        if modifiers.shift {
            let anchor = self
                .browser
                .selection_anchor
                .unwrap_or(self.browser.selected_index);
            self.browser.selection_anchor = Some(anchor);
            let (lo, hi) = if anchor <= index {
                (anchor, index)
            } else {
                (index, anchor)
            };
            self.browser.selected_indices.clear();
            for row in lo..=hi {
                self.browser.selected_indices.insert(row);
            }
            self.browser.selected_index = index;
        } else if modifiers.secondary() {
            if self.browser.selected_indices.is_empty() && self.browser.results_focused {
                self.browser
                    .selected_indices
                    .insert(self.browser.selected_index);
            }
            if !self.browser.selected_indices.remove(&index) {
                self.browser.selected_indices.insert(index);
                self.browser.selected_index = index;
            } else if let Some(&first) = self.browser.selected_indices.iter().next() {
                self.browser.selected_index = first;
            } else {
                self.browser.selected_indices.insert(index);
                self.browser.selected_index = index;
            }
            self.browser.selection_anchor = Some(index);
        } else {
            self.browser.selected_indices.clear();
            self.browser.selected_indices.insert(index);
            self.browser.selection_anchor = Some(index);
            self.browser.selected_index = index;
        }
        self.browser.results_focused = true;
    }

    pub(super) fn browser_tag_target_for_item(
        &self,
        item: &BrowserItemKey,
    ) -> Option<BrowserTagTarget> {
        match item {
            BrowserItemKey::Entry(path, _) => Some(BrowserTagTarget::Path(path.clone())),
            BrowserItemKey::ProjectSample(_, _, asset) => self
                .state
                .as_ref()
                .and_then(|state| state.project.asset(*asset))
                .map(|asset| BrowserTagTarget::Path(asset.path().to_path_buf())),
            BrowserItemKey::Device(class, type_id) => {
                device_tag_key(*class, *type_id).map(BrowserTagTarget::Item)
            }
            BrowserItemKey::Plugin(module, class) => {
                Some(BrowserTagTarget::Item(plugin_tag_key(module, class)))
            }
        }
    }

    pub(super) fn browser_selected_tag_targets(&self, cx: &App) -> Vec<BrowserTagTarget> {
        if !self.browser.results_focused {
            return Vec::new();
        }
        if let Some(sample) = &self.browser.random_context_sample {
            return vec![BrowserTagTarget::Path(sample.path.clone())];
        }
        if self.browser.selected_indices.len() > 1
            && self.browser.section != BrowserSection::ProjectSamples
        {
            let mut out = Vec::with_capacity(self.browser.selected_indices.len());
            for &idx in &self.browser.selected_indices {
                if let Some(item) = self.browser_item_at(idx, cx)
                    && let Some(target) = self.browser_tag_target_for_item(&item)
                    && !out.contains(&target)
                {
                    out.push(target);
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        self.browser_selected_item(cx)
            .and_then(|item| self.browser_tag_target_for_item(&item))
            .into_iter()
            .collect()
    }

    pub(super) fn selected_content_tag(&self, cx: &App) -> Option<&'static str> {
        if self.browser.random_context_sample.is_some() {
            return Some("sample");
        }
        if self.browser.selected_indices.len() > 1 {
            return None;
        }
        self.browser_selected_item(cx)
            .map(|item| item.content_tag())
    }

    pub(super) fn browser_selected_item(&self, cx: &App) -> Option<BrowserItemKey> {
        if !self.browser.results_focused {
            return None;
        }
        if self.browser.section == BrowserSection::ProjectSamples {
            self.browser.project_sample_selection.clone()
        } else {
            self.browser_item_at(self.browser.selected_index, cx)
        }
    }

    pub(super) fn project_sample_current(&self, key: &BrowserItemKey) -> bool {
        let BrowserItemKey::ProjectSample(generation, revision, asset) = key else {
            return false;
        };
        self.browser.section == BrowserSection::ProjectSamples
            && self.browser.results_focused
            && self.browser.project_sample_selection.as_ref() == Some(key)
            && *generation == self.project_generation
            && self.state.as_ref().is_some_and(|state| {
                *revision == state.revision && self.browser_project_sample_importable(state, *asset)
            })
    }

    pub(super) fn project_sample_waveform(
        &self,
        key: &BrowserItemKey,
    ) -> Option<Arc<hex_session::CachedWaveform>> {
        let BrowserItemKey::ProjectSample(_, _, asset) = key else {
            return None;
        };
        if !self.project_sample_current(key) {
            return None;
        }
        self.state.as_ref()?.waveforms.get(asset).cloned()
    }

    pub(super) fn select_project_sample(
        &mut self,
        key: Option<BrowserItemKey>,
        cx: &mut Context<Self>,
    ) {
        self.browser.project_sample_selection = key.clone();
        if self.browser.replacement.is_some() {
            self.preview_replacement(cx);
            return;
        }
        if let Some(key) = key
            && self.browser.auto_audition
        {
            self.play_browser_project_sample_from(&key, 0.0, cx);
        } else {
            self.stop_browser_preview_for_drop();
        }
    }

    pub(super) fn browser_selected_sample(&self, cx: &App) -> Option<PathBuf> {
        if !self.browser.results_focused {
            return None;
        }
        if let Some(entry) = &self.browser.random_context_sample {
            return Some(entry.path.clone());
        }
        self.browser_selected_entry(cx)
            .filter(|entry| entry.kind == EntryKind::WaveAudio)
            .map(|entry| entry.path)
    }

    pub(in crate::editor) fn jump_project_sample(
        &mut self,
        asset: hex_project::AssetId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(revision) = self.state.as_ref().map(|state| state.revision) else {
            return;
        };
        self.checkpoint_browser_history(cx);
        self.browser.open = true;
        self.browser
            .search
            .update(cx, |input, cx| input.set_text("", cx));
        self.apply_browser_source(BrowserSection::ProjectSamples, cx);
        self.restore_browser_selection(
            Some(BrowserItemKey::ProjectSample(
                self.project_generation,
                revision,
                asset,
            )),
            cx,
        );
        self.record_browser_location(cx);
        self.browser.results_focus.focus(window);
    }

    /// The selected sample, or the last one selected if its row is now hidden.
    pub(super) fn browser_reveal_target(&self, cx: &App) -> Option<PathBuf> {
        self.browser_selected_sample(cx).or_else(|| {
            matches!(
                self.browser.section,
                BrowserSection::All
                    | BrowserSection::Samples
                    | BrowserSection::Loved
                    | BrowserSection::Trash
                    | BrowserSection::Place(_)
                    | BrowserSection::Collection(_)
            )
            .then(|| self.browser.last_sample.clone())
            .flatten()
        })
    }

    /// Reveal only the same stable sample painted by the control. A replacement
    /// result or selection cannot turn an old pointer event into a new selection.
    /// Collapsed parent folders open first; the pending reveal then follows their
    /// listings down to the file. This view-only action must not enter the
    /// selection/audition request path.
    pub(super) fn reveal_browser_sample(
        &mut self,
        path: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.browser_place_unavailable()
            || self.browser_reveal_target(cx).as_deref() != Some(path)
        {
            return;
        }
        cx.notify();
        self.browser.tree.status = None;
        if self.focus_visible_browser_sample(path, cx) {
            self.browser.random_context_sample = None;
        } else {
            let query = self.browser.search.read(cx).text();
            if self.browser.samples.results_mode(query) == samples::ResultsMode::Indexed {
                self.browser.tree.status =
                    Some("sample hidden by the current search or filters".into());
                return;
            }
            let Some(ancestor) = self.deepest_visible_ancestor_path(path, cx) else {
                self.browser.tree.status = Some("sample is outside the folders shown here".into());
                return;
            };
            self.checkpoint_browser_history(cx);
            self.browser.random_context_sample = Some(LibraryEntry {
                name: path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                path: path.to_owned(),
                kind: EntryKind::WaveAudio,
            });
            self.expand_browser_ancestors(&ancestor, path, cx);
            self.highlight_deepest_visible_ancestor(path, cx);
        }
        self.browser.results_focused = true;
        self.browser.results_focus.focus(window);
    }

    pub(super) fn restore_browser_selection(
        &mut self,
        selection: Option<BrowserItemKey>,
        cx: &App,
    ) {
        self.browser.random_context_sample = None;
        let index = selection
            .as_ref()
            .and_then(|key| self.browser_history_index(key, cx));
        if let Some(index) = index {
            self.browser.selected_index = index;
            self.browser.results_focused = true;
            self.browser.project_sample_selection =
                selection.filter(|key| matches!(key, BrowserItemKey::ProjectSample(..)));
            self.browser.scroll.scroll_to_item(
                self.browser_scroll_row(index, cx),
                gpui::ScrollStrategy::Top,
            );
        } else {
            self.reset_browser_results();
        }
    }

    /// Relink workers use the captured catalog and its scan coverage together.
    pub(in crate::editor) fn sample_catalog_snapshot(
        &self,
    ) -> (Arc<hex_library::catalog::SampleCatalog>, CatalogCoverage) {
        let samples = &self.browser.samples;
        let coverage = if samples.history_loading() {
            CatalogCoverage::Scanning
        } else if samples.scan_limited {
            CatalogCoverage::Limited
        } else {
            CatalogCoverage::Complete
        };
        (Arc::clone(&samples.catalog), coverage)
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn test_replace_sample_catalog(
        &mut self,
        catalog: hex_library::catalog::SampleCatalog,
    ) {
        self.browser.samples.loaded = true;
        self.browser.samples.replace(catalog);
    }

    pub(super) fn browser_place_unavailable(&self) -> bool {
        matches!(self.browser.section, BrowserSection::Place(_))
            && (self.browser.loading || self.browser.error.is_some())
    }

    pub(super) fn browser_devices_first(&self, cx: &App) -> bool {
        self.browser.section == BrowserSection::All
            && !self.browser.search.read(cx).text().is_empty()
    }

    pub(super) fn browser_rows(&self, cx: &App) -> BrowserRows {
        let file_count = if self.browser.section == BrowserSection::ProjectSamples {
            self.browser_project_samples(cx)
                .map_or(0, |list| list.rows.len())
        } else {
            self.browser_visible_entries(cx).len()
        };
        self.browser_rows_for_file_count(file_count, cx)
    }

    fn browser_rows_for_file_count(&self, file_count: usize, cx: &App) -> BrowserRows {
        BrowserRows::new(
            file_count,
            self.browser_visible_devices(cx).len(),
            self.browser_visible_plugins(cx).len(),
            self.browser_devices_first(cx),
        )
    }

    pub(super) fn browser_file_row_start(&self, cx: &App) -> usize {
        if self.browser_devices_first(cx) {
            // The number of files does not affect the start of their range.
            self.browser_rows_for_file_count(0, cx).files.start
        } else {
            0
        }
    }

    pub(super) fn painted_browser_file_index(
        &self,
        painted_index: usize,
        path: &std::path::Path,
        kind: EntryKind,
        cx: &App,
    ) -> Option<usize> {
        let files = self.browser_visible_entries(cx);
        let start = self.browser_file_row_start(cx);
        let matches = |entry: &LibraryEntry| entry.path == path && entry.kind == kind;
        if painted_index
            .checked_sub(start)
            .and_then(|i| files.get(i))
            .is_some_and(matches)
        {
            return Some(painted_index);
        }
        files.iter().position(matches).map(|local| start + local)
    }

    pub(super) fn browser_result_count(&self, cx: &App) -> usize {
        let rows = self.browser_rows(cx);
        rows.files.len() + rows.devices.len() + rows.plugins.len()
    }

    pub(super) fn browser_selected_entry(&self, cx: &App) -> Option<LibraryEntry> {
        let local = self
            .browser
            .selected_index
            .checked_sub(self.browser_file_row_start(cx))?;
        self.browser_visible_entries(cx).get(local).cloned()
    }

    /// A selected row already passed the project owner's import checks on
    /// this exact snapshot. A queued or stale gesture must validate its own asset.
    pub(in crate::editor) fn browser_project_sample_importable(
        &self,
        state: &hex_session::service::ViewState,
        asset: hex_project::AssetId,
    ) -> bool {
        self.browser
            .project_samples
            .borrow()
            .as_ref()
            .is_some_and(|list| {
                list.is_current(self.project_generation, state)
                    && list
                        .rows
                        .get(self.browser.selected_index)
                        .is_some_and(|row| row.asset == asset)
            })
            || state.project.existing_import_frames(asset).is_ok()
    }

    pub(super) fn browser_project_samples(&self, cx: &App) -> Option<Rc<ProjectSampleCache>> {
        let Some(state) = &self.state else {
            self.browser.project_samples.borrow_mut().take();
            return None;
        };
        let text = self.browser.search.read(cx).text();
        let filter = self.browser.samples.filter(text);
        let allows_sample = filter.groups("sample", None).is_some();
        let text = filter.text.as_ref();
        let mut cache = self.browser.project_samples.borrow_mut();
        let current = cache.as_ref().filter(|cached| {
            cached.allows_sample == allows_sample
                && cached.is_current(self.project_generation, state)
        });
        if let Some(cached) = current
            && (cached.query == text
                || (text.is_ascii() && cached.query.eq_ignore_ascii_case(text)))
        {
            return Some(Rc::clone(cached));
        }
        let query = text.to_lowercase();
        if let Some(cached) = current
            && cached.query == query
        {
            return Some(Rc::clone(cached));
        }
        let mut rows: Vec<_> = state
            .project
            .importable_assets()
            .take_while(|_| allows_sample)
            .filter_map(|asset| {
                let name = asset.path().file_name()?.to_string_lossy();
                let folded = name.to_lowercase();
                folded
                    .contains(&query)
                    .then_some((folded, asset.id(), name))
            })
            .collect();
        // Equal folded names use the existing asset-id tie break.
        rows.sort_unstable();
        let list = Rc::new(ProjectSampleCache {
            generation: self.project_generation,
            revision: state.revision,
            project: Arc::downgrade(&state.project),
            query,
            allows_sample,
            rows: rows
                .into_iter()
                .map(|(_, asset, name)| ProjectSample {
                    asset,
                    name: name.into_owned(),
                })
                .collect(),
        });
        *cache = Some(Rc::clone(&list));
        Some(list)
    }

    pub(super) fn browser_visible_entries(&self, cx: &App) -> Arc<Vec<LibraryEntry>> {
        if self.browser.section == BrowserSection::ProjectSamples {
            return Arc::new(Vec::new());
        }
        if self.browser_place_unavailable() {
            return Arc::new(Vec::new());
        }
        let query = self.browser.search.read(cx).text().to_lowercase();
        let listing = self
            .browser
            .listing
            .as_ref()
            .filter(|listing| listing.directory == self.browser.directory);
        let mode = self.browser.samples.results_mode(&query);
        let base = match &self.browser.section {
            BrowserSection::Loved | BrowserSection::Trash => {
                return self.browser.ratings.source(
                    self.browser.section == BrowserSection::Loved,
                    &self.browser.samples.filter(&query),
                );
            }
            BrowserSection::Samples if mode == samples::ResultsMode::Hierarchy => {
                self.browser.tree.roots(self.sample_roots())
            }
            BrowserSection::Samples => self.browser.samples.visible(&query),
            BrowserSection::Place(root) if mode == samples::ResultsMode::Indexed => self
                .browser
                .samples
                .visible_with_listing(&query, Some(root), listing),
            BrowserSection::Place(_) => self.browser.samples.folder(&query, listing, false),
            BrowserSection::Collection(index) => self
                .browser
                .layout
                .collection_name(*index)
                .map(|name| self.browser.samples.visible_collection(&query, name))
                .unwrap_or_else(|| Arc::new(Vec::new())),
            BrowserSection::All if mode == samples::ResultsMode::Hierarchy => {
                let mut roots = self.sample_roots();
                roots.push(self.browser.directory.clone());
                self.browser.tree.roots(roots)
            }
            BrowserSection::All => self
                .browser
                .samples
                .visible_with_listing(&query, None, listing),
            BrowserSection::Projects => self.browser.samples.folder(&query, listing, true),
            BrowserSection::Instruments if self.browser.device_class_filter.is_none() => {
                let files = self.browser.samples.folder(&query, listing, false);
                return self.browser.ratings.visible(Arc::new(
                    files
                        .iter()
                        .filter(|entry| {
                            matches!(entry.kind, EntryKind::LibraryItem | EntryKind::WaveAudio)
                        })
                        .cloned()
                        .collect(),
                ));
            }
            BrowserSection::Instruments
            | BrowserSection::Plugins
            | BrowserSection::Modulators
            | BrowserSection::ProjectSamples => Arc::new(Vec::new()),
        };
        // A flat content result must not inherit unfiltered children from an expanded folder.
        if self.browser.samples.has_content_filter(&query) {
            return self.browser.ratings.visible(base);
        }
        self.browser.ratings.visible(self.browser.tree.visible(
            base,
            &query,
            match self.browser.section {
                BrowserSection::Samples => tree::Files::Samples,
                BrowserSection::Projects => tree::Files::Projects,
                _ => tree::Files::All,
            },
        ))
    }

    pub(super) fn browser_visible_devices(
        &self,
        cx: &App,
    ) -> Vec<(
        hex_engine::NativeDeviceClass,
        hex_engine::NativeDeviceCatalogEntry,
    )> {
        let collection_devices = match self.browser.section {
            BrowserSection::All | BrowserSection::Instruments => None,
            BrowserSection::Collection(index) => {
                let Some(item) = self.browser.layout.collections.get(index) else {
                    return Vec::new();
                };
                if item.devices.is_empty() {
                    return Vec::new();
                }
                Some(&item.devices)
            }
            _ => return Vec::new(),
        };
        let query = self.browser.search.read(cx).text();
        let filter = self.browser.samples.filter(query);
        let active_tag = self.browser.samples.tag_filter.as_deref();
        self.browser
            .device_catalog
            .as_ref()
            .and_then(|catalog| catalog.as_ref().ok())
            .into_iter()
            .flatten()
            .filter(|(class, entry)| {
                if self.browser.section == BrowserSection::Instruments
                    && self
                        .browser
                        .device_class_filter
                        .is_some_and(|wanted| *class != wanted)
                {
                    return false;
                }
                let collection_ok = collection_devices.is_none_or(|allowed| {
                    layout::collection_device_key(*class, entry.type_id)
                        .is_some_and(|key| allowed.contains(&key))
                });
                if !collection_ok {
                    return false;
                }
                let Some(groups) = filter.groups("device", Some(content::device_role(*class)))
                else {
                    return false;
                };
                let Some(tag_key) = device_tag_key(*class, entry.type_id) else {
                    return false;
                };
                self.browser.samples.catalog.item_matches_query(
                    &tag_key,
                    &entry.name,
                    &filter.text,
                    active_tag,
                    groups,
                )
            })
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_rows_orders_devices_first_only_when_requested() {
        let file_first = BrowserRows::new(3, 2, 4, false);
        assert_eq!(file_first.files, 0..3);
        assert_eq!(file_first.devices, 3..5);
        assert_eq!(file_first.plugins, 5..9);

        let devices_first = BrowserRows::new(3, 2, 4, true);
        assert_eq!(devices_first.devices, 0..2);
        assert_eq!(devices_first.plugins, 2..6);
        assert_eq!(devices_first.files, 6..9);
    }
}
