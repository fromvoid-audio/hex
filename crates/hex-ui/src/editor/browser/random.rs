//! One random rank in the current filtered file projection (`r`) or across all
//! subfolders inside the active place and filter context (`cmd+option+r`), expanding
//! collapsed ancestor folders automatically so the picked file is focused. This
//! owner never scans disk directly, inserts project content, or prepares audio.
//! Existing tree workers, row offsets/history, UniformList and selection
//! audition retain those contracts.
use super::random_rank::{audio_count_excluding, audio_index, audio_index_excluding};
use super::*;
use gpui::{Bounds, Pixels, fill, point, size};

impl EditorView {
    pub(in crate::editor) fn browser_random_sample(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.browser.open || self.browser_place_unavailable() {
            return;
        }
        let entries = self.browser_visible_entries(cx);
        let count = entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::WaveAudio)
            .count();
        if count == 0 {
            return;
        }
        let Some(index) = audio_index(&entries, fastrand::usize(..count)) else {
            return;
        };
        let Some(row) = self.browser_file_row_start(cx).checked_add(index) else {
            return;
        };
        let Some(entry) = entries.get(index) else {
            return;
        };
        let path = entry.path.clone();
        self.checkpoint_browser_history(cx);
        self.browser.random_context_sample = None;
        self.browser.selected_index = row;
        self.browser.results_focused = true;
        self.browser
            .scroll
            .scroll_to_item(row, gpui::ScrollStrategy::Top);
        self.browser.results_focus.focus(window);
        self.browser_selection_audition(Some(path), cx);
        cx.notify();
    }

    /// Cached in-memory pool of audio samples matching the active browser place
    /// and filter context (search query, tags, tag groups, collection), across
    /// all subfolders regardless of whether folders are expanded in the tree.
    fn browser_random_context_entries(&self, cx: &App) -> Arc<Vec<LibraryEntry>> {
        if self.browser_place_unavailable() {
            return Arc::new(Vec::new());
        }
        let query = self.browser.search.read(cx).text().to_lowercase();
        let listing = self
            .browser
            .listing
            .as_ref()
            .filter(|listing| listing.directory == self.browser.directory);
        let indexed = match &self.browser.section {
            BrowserSection::Loved | BrowserSection::Trash => {
                return self.browser_visible_entries(cx);
            }
            BrowserSection::Samples => self.browser.samples.visible(&query),
            BrowserSection::Place(root) => {
                self.browser
                    .samples
                    .visible_with_listing(&query, Some(root), listing)
            }
            BrowserSection::Collection(index) => self
                .browser
                .layout
                .collection_name(*index)
                .map(|name| self.browser.samples.visible_collection(&query, name))
                .unwrap_or_else(|| Arc::new(Vec::new())),
            BrowserSection::All => self
                .browser
                .samples
                .visible_with_listing(&query, None, listing),
            BrowserSection::Projects
            | BrowserSection::Instruments
            | BrowserSection::Plugins
            | BrowserSection::Modulators
            | BrowserSection::ProjectSamples => return Arc::new(Vec::new()),
        };
        let indexed = self.browser.ratings.visible(indexed);
        if indexed
            .iter()
            .any(|entry| entry.kind == EntryKind::WaveAudio)
        {
            return indexed;
        }
        // When browsing an unindexed place (such as Home) or before the first
        // catalog scan completes with no active filter, still honor expanded rows.
        if query.is_empty()
            && !self.browser.samples.has_active_filters()
            && self.browser.samples.collection_filter.is_none()
        {
            return self.browser_visible_entries(cx);
        }
        indexed
    }

    /// Highlight one row alone; earlier click rows no longer match a moved selection.
    fn select_revealed_row(&mut self, row: usize) {
        if self.browser.selected_index != row {
            self.browser.selected_indices.clear();
            self.browser.selection_anchor = None;
        }
        self.browser.selected_index = row;
        self.browser
            .scroll
            .scroll_to_item(row, gpui::ScrollStrategy::Top);
    }

    pub(super) fn focus_visible_browser_sample(
        &mut self,
        path: &std::path::Path,
        cx: &App,
    ) -> bool {
        let visible = self.browser_visible_entries(cx);
        let files_start = self.browser_file_row_start(cx);
        let Some(visible_index) = visible.iter().position(|entry| entry.path == path) else {
            return false;
        };
        let Some(row) = files_start.checked_add(visible_index) else {
            return false;
        };
        self.select_revealed_row(row);
        true
    }

    pub(super) fn deepest_visible_ancestor_path(
        &self,
        path: &std::path::Path,
        cx: &App,
    ) -> Option<PathBuf> {
        let visible = self.browser_visible_entries(cx);
        visible
            .iter()
            .filter(|entry| entry.kind == EntryKind::Directory && path.starts_with(&entry.path))
            .max_by_key(|entry| entry.path.components().count())
            .map(|entry| entry.path.clone())
    }

    pub(super) fn highlight_deepest_visible_ancestor(&mut self, path: &std::path::Path, cx: &App) {
        let visible = self.browser_visible_entries(cx);
        let files_start = self.browser_file_row_start(cx);
        if let Some(ancestor_index) = visible
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry.kind == EntryKind::Directory && path.starts_with(&entry.path)
            })
            .max_by_key(|(_, entry)| entry.path.components().count())
            .map(|(index, _)| index)
            && let Some(row) = files_start.checked_add(ancestor_index)
        {
            self.select_revealed_row(row);
        }
    }

    /// Completes focus/scroll to a pending random or shown sample once its
    /// automatically expanded ancestor folders finish scanning. Keeps audition
    /// running across intermediate directory completions. A complete listing
    /// without the sample ends the reveal at its containing folder.
    pub(super) fn reconcile_random_context_reveal(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(picked) = self.browser.random_context_sample.clone() else {
            return false;
        };
        if !self.browser.open || !self.browser.results_focused {
            self.browser.random_context_sample = None;
            return false;
        }
        if self.focus_visible_browser_sample(&picked.path, cx) {
            self.browser.random_context_sample = None;
        } else {
            self.highlight_deepest_visible_ancestor(&picked.path, cx);
            if let Some(ancestor) = self.deepest_visible_ancestor_path(&picked.path, cx)
                && let Some(reason) = self.browser.tree.missing_child_reason(&ancestor)
            {
                self.browser.tree.status = Some(reason);
                self.browser.random_context_sample = None;
            }
        }
        true
    }

    /// Picks a random audio sample across all subfolders in the active browser
    /// place/section and current filter context (`Cmd+Option+R`), automatically
    /// expanding collapsed ancestor folders to focus and scroll to the file.
    pub(in crate::editor) fn browser_random_sample_in_context(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.browser.open || self.browser_place_unavailable() {
            return;
        }
        let pool = self.browser_random_context_entries(cx);
        let current = self.browser_selected_sample(cx);
        let count = audio_count_excluding(&pool, current.as_deref());
        if count == 0 {
            return;
        }
        let Some(index) =
            audio_index_excluding(&pool, current.as_deref(), fastrand::usize(..count))
        else {
            return;
        };
        let Some(picked) = pool.get(index).cloned() else {
            return;
        };
        self.checkpoint_browser_history(cx);
        if self.focus_visible_browser_sample(&picked.path, cx) {
            self.browser.random_context_sample = None;
        } else {
            self.browser.random_context_sample = Some(picked.clone());
            if let Some(ancestor) = self.deepest_visible_ancestor_path(&picked.path, cx) {
                self.expand_browser_ancestors(&ancestor, &picked.path, cx);
            }
            if self.focus_visible_browser_sample(&picked.path, cx) {
                self.browser.random_context_sample = None;
            } else {
                self.highlight_deepest_visible_ancestor(&picked.path, cx);
            }
        }
        self.browser.results_focused = true;
        self.browser.results_focus.focus(window);
        self.browser_selection_audition(Some(picked.path), cx);
        cx.notify();
    }

    pub(super) fn browser_random_button(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let enabled = !self.browser_place_unavailable()
            && (self
                .browser_visible_entries(cx)
                .iter()
                .any(|entry| entry.kind == EntryKind::WaveAudio)
                || self
                    .browser_random_context_entries(cx)
                    .iter()
                    .any(|entry| entry.kind == EntryKind::WaveAudio));
        let description = theme::text(shortcut!(
            "random sample · r (folder) · ",
            cmd,
            "+",
            option,
            "+r (all matching)"
        ));
        // Draw an outlined die in the theme's muted ink so it matches sibling
        // browser icons instead of painting a solid bright block.
        let icon = canvas(
            |bounds, _, _| bounds,
            |_, bounds: Bounds<Pixels>, window: &mut Window, cx| {
                let active_theme = theme::ActiveTheme::get(cx);
                let ink = active_theme.color(theme::PaletteRole::Muted);
                let face = Bounds::new(
                    bounds.origin + point(px(1.0), px(1.0)),
                    size(px(12.0), px(12.0)),
                );
                window.paint_quad(gpui::quad(
                    face,
                    px(2.5),
                    gpui::transparent_black(),
                    px(1.2),
                    rgb(ink),
                    gpui::BorderStyle::Solid,
                ));
                for (x, y) in [(3.5, 3.5), (8.7, 3.5), (6.1, 6.1), (3.5, 8.7), (8.7, 8.7)] {
                    let pip =
                        Bounds::new(bounds.origin + point(px(x), px(y)), size(px(1.8), px(1.8)));
                    window.paint_quad(fill(pip, rgb(ink)).corner_radii(px(0.9)));
                }
            },
        )
        .size(px(14.0));
        hex_widgets::action_surface(theme::action_style(&*cx))
            .rounded_full()
            .child(icon)
            .id("browser-random-sample")
            .debug_selector(|| "browser-random-sample".into())
            .w(px(22.0))
            .h(px(22.0))
            .when(!enabled, |style| style.opacity(0.4))
            .tooltip(move |_, cx| {
                cx.new(|_| super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: description.clone(),
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.prevent_default();
                    if event.modifiers.secondary() {
                        view.browser_random_sample_in_context(window, cx);
                    } else {
                        view.browser_random_sample(window, cx);
                    }
                }),
            )
    }
}
