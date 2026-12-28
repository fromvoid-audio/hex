//! File clipboard local to the browser. The document and text clipboards are
//! independent. Capture paths now and read the actual contents on paste.
use super::*;
use hex_session::service::{collect_library_item_media, copy_browser_entry};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) enum CopyAction {
    Copy,
    Duplicate,
    Paste,
}

impl EditorView {
    // File creation must see the hardware-repeat flag, which keymap actions drop.
    pub(in crate::editor) fn browser_copy_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = &event.keystroke;
        if key.modifiers != gpui::Modifiers::secondary_key()
            || !self.browser.results_focus.is_focused(window)
        {
            return false;
        }
        let action = match key.key.as_str() {
            "c" => CopyAction::Copy,
            "d" => CopyAction::Duplicate,
            "v" => CopyAction::Paste,
            _ => return false,
        };
        if !event.is_held {
            self.browser_copy_shortcut(action, window, cx);
            if action == CopyAction::Copy {
                // Keep the existing sample mark for repeated placement with plain V.
                self.mark_browser_sample(false, window, cx);
            }
        }
        true
    }

    fn browser_copy_shortcut(
        &mut self,
        action: CopyAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.browser.section == BrowserSection::Trash {
            return;
        }
        let target = self
            .browser
            .results_focused
            .then(|| self.browser_selected_entry(cx))
            .flatten();
        let (path, kind) = if let Some(entry) = target {
            (entry.path, entry.kind)
        } else if action == CopyAction::Paste
            && let Some(directory) = self.current_folder_target()
        {
            (directory.to_owned(), EntryKind::Directory)
        } else {
            return;
        };
        self.browser_entry_action(
            EntryAction::Clipboard(action, kind),
            path,
            self.browser.scan_generation(),
            window,
            cx,
        );
    }

    pub(super) fn copy_browser_items(
        &mut self,
        action: CopyAction,
        kind: EntryKind,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let (items, destination) = match action {
            CopyAction::Paste => {
                let mut directory = path;
                if kind != EntryKind::Directory && !directory.pop() {
                    return;
                }
                (self.browser.copied_entries.clone(), Some(directory))
            }
            CopyAction::Copy | CopyAction::Duplicate => {
                let offset = self.browser_file_row_start(cx);
                let mut items: Vec<_> = self
                    .browser_visible_entries(cx)
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| self.browser.selected_indices.contains(&(index + offset)))
                    .map(|(_, entry)| (entry.path.clone(), entry.kind))
                    .collect();
                if !items.iter().any(|(selected, _)| *selected == path) {
                    items = vec![(path, kind)];
                }
                if items.iter().any(|(source, kind)| {
                    *kind == EntryKind::Directory && !self.can_edit_folder(source)
                }) {
                    self.browser.tree.status = Some("choose files or subfolders".into());
                    cx.notify();
                    return;
                }
                if action == CopyAction::Copy {
                    self.status = format!("copied {} to browser clipboard", items.len());
                    self.browser.copied_entries = items;
                    cx.notify();
                    return;
                }
                (items, None)
            }
        };
        if items.is_empty() {
            return;
        }
        self.browser.file_transfer_pending = true;
        self.browser.tree.status = None;
        #[cfg(test)]
        let environment = Arc::clone(&self.test_environment);
        cx.spawn(async move |this, cx| {
            let (completed, result) = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _environment = environment;
                    let mut completed = 0;
                    let result = items.iter().try_for_each(|(source, kind)| {
                        copy_item(source, *kind, destination.as_deref())?;
                        completed += 1;
                        Ok::<_, std::io::Error>(())
                    });
                    (completed, result)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.browser.file_transfer_pending = false;
                view.refresh_browser_tree(cx);
                match result {
                    Ok(()) => view.status = format!("browser copies created · {completed}"),
                    Err(error) => {
                        view.browser.tree.status =
                            Some(format!("copy stopped · {completed} copied · {error}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn copy_item(source: &Path, kind: EntryKind, destination: Option<&Path>) -> std::io::Result<()> {
    let parent = source
        .parent()
        .ok_or_else(|| std::io::Error::other("missing source folder"))?;
    let directory = destination.unwrap_or(parent);
    let folder = kind == EntryKind::Directory;
    if kind == EntryKind::LibraryItem && parent != directory {
        if !std::fs::symlink_metadata(source)?.is_file()
            || !std::fs::symlink_metadata(directory)?.is_dir()
        {
            return Err(std::io::Error::other("file or folder changed"));
        }
        collect_library_item_media(source, directory)?;
    }
    copy_browser_entry(source, directory, folder)?;
    Ok(())
}
