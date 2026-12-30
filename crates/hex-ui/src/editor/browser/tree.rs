//! Bounded inline folder snapshots. Only the worker calls the filesystem.
use super::*;

mod state;
use state::MAX_DEPTH;
pub(super) use state::{Disclosure, Files, Tree, row_id};

impl EditorView {
    fn start_browser_tree_worker(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.browser.tree.next() else {
            return;
        };
        #[cfg(test)]
        let test_environment = std::sync::Arc::clone(&self.test_environment);
        #[cfg(test)]
        let test_gate = self.browser.tree.test_scan_gate.take();
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let path = request.path.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    #[cfg(test)]
                    if let Some(gate) = test_gate {
                        gate.wait().await;
                    }
                    scan_directory(path)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let selection = view.browser_selected_item(cx);
                view.browser.tree.complete(request, result);
                if !view.reconcile_random_context_reveal(cx) {
                    view.restore_browser_tree_selection(selection, cx);
                }
                view.start_browser_tree_worker(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn restore_browser_tree_selection(
        &mut self,
        selection: Option<BrowserItemKey>,
        cx: &mut Context<Self>,
    ) {
        let Some(selection) = selection else {
            return;
        };
        let entries = self.browser_visible_entries(cx);
        let index = match selection {
            BrowserItemKey::Entry(path, kind) => {
                if let Some(index) = entries.iter().position(|entry| entry.path == path) {
                    if entries[index].kind != kind || kind != EntryKind::WaveAudio {
                        self.browser_selection_audition(None, cx);
                    }
                    (entries[index].kind == kind).then(|| self.browser_file_row_start(cx) + index)
                } else {
                    self.browser_selection_audition(None, cx);
                    entries
                        .iter()
                        .enumerate()
                        .filter(|(_, entry)| {
                            entry.kind == EntryKind::Directory && path.starts_with(&entry.path)
                        })
                        .max_by_key(|(_, entry)| entry.path.components().count())
                        .map(|(index, _)| self.browser_file_row_start(cx) + index)
                }
            }
            BrowserItemKey::Device(class, id) => {
                self.browser_history_index(&BrowserItemKey::Device(class, id), cx)
            }
            BrowserItemKey::Plugin(path, id) => {
                self.browser_history_index(&BrowserItemKey::Plugin(path, id), cx)
            }
            key @ BrowserItemKey::ProjectSample(..) => self.browser_history_index(&key, cx),
        };
        if let Some(index) = index {
            if self.browser.selected_index != index {
                // Clicked row numbers do not follow rows that moved.
                self.browser.selected_indices.clear();
                self.browser.selection_anchor = None;
            }
            self.browser.selected_index = index;
        } else {
            self.reset_browser_results();
        }
    }

    pub(super) fn toggle_browser_folder(
        &mut self,
        path: PathBuf,
        keep_others: bool,
        cx: &mut Context<Self>,
    ) {
        self.checkpoint_browser_history(cx);
        self.browser.random_context_sample = None;
        let selection = self.browser_selected_item(cx);
        let folder = BrowserItemKey::Entry(path.clone(), EntryKind::Directory);
        let previous_row = if self.browser.tree.expanded.contains(&path) {
            self.browser.tree.close(&path);
            None
        } else if self.browser.tree.depth(&path) >= MAX_DEPTH {
            self.browser.tree.status = Some("folder tree depth limit reached".into());
            None
        } else {
            let row = self.browser_history_index(&folder, cx);
            self.browser.tree.open(path.clone(), keep_others);
            row
        };
        self.restore_browser_tree_selection(selection, cx);
        if let Some(index) = self.browser_history_index(&folder, cx) {
            if let Some(previous_row) = previous_row
                && self.browser.tree.expanded.contains(&path)
            {
                let mut scroll = self.browser.scroll.0.borrow_mut();
                let mut offset = scroll.base_handle.offset();
                let row_height = px(ROW_HEIGHT);
                let top = offset.y + row_height * previous_row;
                let height = scroll.base_handle.bounds().size.height;
                if height > px(0.0) && top < height && top + row_height > px(0.0) {
                    // Closing an earlier branch can shift the folder's row.
                    // Preserve its viewport position before its children arrive below it.
                    offset.y = (top - row_height * index).min(px(0.0));
                    scroll.deferred_scroll_to_item = None;
                    scroll.base_handle.set_offset(offset);
                }
            }
            if !self.browser.results_focused {
                self.browser.selected_index = index;
                self.browser.results_focused = true;
            }
        }
        self.start_browser_tree_worker(cx);
        cx.notify();
    }

    pub(in crate::editor) fn browser_collapse_folder(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.browser.results_focused {
            return;
        }
        self.checkpoint_browser_history(cx);
        self.browser.random_context_sample = None;
        let entries = self.browser_visible_entries(cx);
        let Some(entry) = self.browser_selected_entry(cx) else {
            return;
        };
        if entry.kind == EntryKind::Directory && self.browser.tree.expanded.contains(&entry.path) {
            self.toggle_browser_folder(entry.path.clone(), true, cx);
        } else if let Some(index) = entries.iter().position(|candidate| {
            candidate.kind == EntryKind::Directory
                && entry.path.parent() == Some(candidate.path.as_path())
        }) {
            let index = self.browser_file_row_start(cx) + index;
            self.browser.selected_index = index;
            self.browser.results_focused = true;
            self.browser_selection_audition(None, cx);
            self.browser
                .scroll
                .scroll_to_item(index, gpui::ScrollStrategy::Top);
            cx.notify();
        }
    }

    pub(super) fn reveal_created_folder(
        &mut self,
        parent: &std::path::Path,
        cx: &mut Context<Self>,
    ) {
        if !self.browser.tree.expanded.contains(parent) {
            self.toggle_browser_folder(parent.to_owned(), true, cx);
        }
    }

    pub(super) fn expand_browser_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.browser.tree.expanded.contains(&path) {
            self.toggle_browser_folder(path, false, cx);
        } else {
            let entries = self.browser_visible_entries(cx);
            if let Some(index) = entries
                .iter()
                .position(|entry| entry.path.parent() == Some(path.as_path()))
            {
                let entry = &entries[index];
                let index = self.browser_file_row_start(cx) + index;
                self.browser.selected_index = index;
                self.browser.results_focused = true;
                self.browser_selection_audition(
                    (entry.kind == EntryKind::WaveAudio).then(|| entry.path.clone()),
                    cx,
                );
                self.browser
                    .scroll
                    .scroll_to_item(index, gpui::ScrollStrategy::Top);
                cx.notify();
            }
        }
    }

    pub(super) fn expand_browser_ancestors(
        &mut self,
        ancestor: &std::path::Path,
        target: &std::path::Path,
        cx: &mut Context<Self>,
    ) {
        let base_depth = self.browser.tree.depth(ancestor);
        // An open folder that does not list the next child is out of date or failed.
        self.browser.tree.reload(ancestor);
        let chain = state::ancestor_chain(ancestor, target);
        for (offset, dir) in chain.into_iter().enumerate() {
            if base_depth.saturating_add(offset) >= MAX_DEPTH {
                break;
            }
            self.browser.tree.open(dir, false);
        }
        self.start_browser_tree_worker(cx);
    }

    pub(super) fn refresh_browser_tree(&mut self, cx: &mut Context<Self>) {
        self.clear_browser_waveform_cache();
        self.refresh_browser_folder_listings(cx);
        self.refresh_sample_catalog(cx);
    }

    pub(in crate::editor) fn refresh_browser_folder_listings(&mut self, cx: &mut Context<Self>) {
        self.browser.tree.refresh();
        if matches!(
            self.browser.section,
            BrowserSection::Place(_)
                | BrowserSection::Projects
                | BrowserSection::All
                | BrowserSection::Instruments
        ) {
            self.request_browser_scan(self.browser.directory.clone(), cx);
        }
        self.start_browser_tree_worker(cx);
        cx.notify();
    }

    pub(super) fn reconcile_browser_tree_requests(&mut self, cx: &mut Context<Self>) {
        if !self.browser.tree.dirty.replace(false) {
            return;
        }
        let entries = self.browser_visible_entries(cx);
        if self.browser.tree.dirty.get() {
            // GPUI suppresses invalidation during render. Notify after this
            // projection finishes, even when no folder worker starts; stable
            // roots stay clean, so no further callback is scheduled.
            let entity = cx.entity().downgrade();
            cx.defer(move |cx| {
                if let Some(entity) = entity.upgrade() {
                    cx.notify(entity.entity_id());
                }
            });
        }
        let needed: Vec<_> = entries
            .iter()
            .filter(|entry| {
                entry.kind == EntryKind::Directory
                    && self.browser.tree.expanded.contains(&entry.path)
                    && self.browser.tree.nodes.get(&entry.path).is_none_or(|node| {
                        node.listing.is_none() && node.error.is_none() && !node.queued
                    })
            })
            .map(|entry| entry.path.clone())
            .collect();
        for path in needed {
            self.browser.tree.queue(path);
        }
        self.start_browser_tree_worker(cx);
    }
}
