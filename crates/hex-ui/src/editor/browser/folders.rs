//! File and folder menus capture native paths and a listing generation. Resolve and
//! mutate filesystem entries only on the browser worker.
use super::super::context_menu::EditorContextAction;
use super::*;
use crate::context_menu::MenuItem;
use gpui::{PromptButton, PromptLevel};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) enum EntryAction {
    New,
    Clipboard(CopyAction, EntryKind),
    Rename(EntryKind),
    Trash(EntryKind),
}

impl EntryAction {
    fn kind(self) -> EntryKind {
        match self {
            Self::New => EntryKind::Directory,
            Self::Rename(kind) | Self::Trash(kind) | Self::Clipboard(_, kind) => kind,
        }
    }

    fn changed_message(self) -> &'static str {
        if self.kind() == EntryKind::Directory {
            "folder changed · choose it again"
        } else {
            "file changed · choose it again"
        }
    }
}

pub(super) enum EntryChange {
    Create(PathBuf),
    Trash(EntryKind),
}

impl EditorView {
    pub(super) fn folder_edit_busy(&self) -> bool {
        self.browser.file_transfer_pending
            || self.browser.collecting_samples
            || self.persistence.opening_project
    }

    pub(super) fn current_folder_target(&self) -> Option<&Path> {
        let path = &self.browser.directory;
        let available = match &self.browser.section {
            BrowserSection::Place(root) => {
                path.starts_with(root) && !self.browser_place_unavailable()
            }
            BrowserSection::Projects => self
                .projects_folder()
                .is_some_and(|root| path.starts_with(root)),
            _ => false,
        };
        (available && !self.browser.loading && self.browser.error.is_none())
            .then_some(path.as_path())
    }

    fn folder_roots(&self) -> impl Iterator<Item = &Path> {
        self.browser
            .places
            .iter()
            .map(PathBuf::as_path)
            .chain(self.projects_folder())
            .chain([self.browser.home.as_path()])
    }

    pub(super) fn can_edit_folder(&self, path: &Path) -> bool {
        path.file_name().is_some()
            && !self.browser.directory.starts_with(path)
            && !self.library_folder().starts_with(path)
            && !self.folder_roots().any(|root| root.starts_with(path))
    }

    pub(super) fn entry_target_current(
        &self,
        path: &Path,
        generation: u64,
        action: EntryAction,
        cx: &App,
    ) -> bool {
        let kind = action.kind();
        let create = matches!(
            action,
            EntryAction::New | EntryAction::Clipboard(CopyAction::Paste, EntryKind::Directory)
        );
        !self.folder_edit_busy()
            && self.browser.scan_generation() == generation
            && !self.browser_place_unavailable()
            && ((create && self.current_folder_target() == Some(path))
                || ((create || kind != EntryKind::Directory || self.can_edit_folder(path))
                    && self
                        .browser_visible_entries(cx)
                        .iter()
                        .any(|entry| entry.path == path && entry.kind == kind)))
    }

    pub(super) fn open_current_folder_menu(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.current_folder_target().map(Path::to_owned) else {
            return;
        };
        window.prevent_default();
        cx.stop_propagation();
        self.open_browser_path_menu(path.clone(), None, event.position, window, cx);
        self.append_entry_actions(&path, EntryKind::Directory);
    }

    pub(super) fn append_entry_actions(&mut self, path: &Path, kind: EntryKind) {
        // Trash in the ratings sidebar is a filter with a Restore command.
        if self.folder_edit_busy() || self.browser.section == BrowserSection::Trash {
            return;
        }
        let generation = self.browser.scan_generation();
        let folder = kind == EntryKind::Directory;
        let editable = !folder || self.can_edit_folder(path);
        let Some(menu) = self.interaction.context_menu.as_mut() else {
            return;
        };
        for (label, action, enabled) in [
            ("new folder…", EntryAction::New, folder),
            (
                "duplicate",
                EntryAction::Clipboard(CopyAction::Duplicate, kind),
                editable,
            ),
            (
                "copy",
                EntryAction::Clipboard(CopyAction::Copy, kind),
                editable,
            ),
            (
                "paste",
                EntryAction::Clipboard(CopyAction::Paste, kind),
                folder && !self.browser.copied_entries.is_empty(),
            ),
            ("rename…", EntryAction::Rename(kind), editable),
            ("move to trash…", EntryAction::Trash(kind), editable),
        ] {
            if enabled {
                menu.items.push(MenuItem {
                    label,
                    swatch: None,
                    checked: false,
                    action: EditorContextAction::BrowserEntry(action, path.to_owned(), generation),
                });
            }
        }
    }

    pub(in crate::editor) fn browser_entry_action(
        &mut self,
        action: EntryAction,
        path: PathBuf,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.entry_target_current(&path, generation, action, cx) {
            self.browser.tree.status = Some(action.changed_message().into());
            cx.notify();
            return;
        }
        match action {
            EntryAction::New => self.begin_new_folder(path, window, cx),
            EntryAction::Clipboard(operation, kind) => {
                self.copy_browser_items(operation, kind, path, cx);
            }
            EntryAction::Rename(kind) => {
                let entries = self.browser_visible_entries(cx);
                if let Some(entry) = entries
                    .iter()
                    .find(|entry| entry.path == path && entry.kind == kind)
                {
                    self.begin_file_rename(entry, window, cx);
                }
            }
            EntryAction::Trash(kind) => {
                let (title, warning) = if kind == EntryKind::Directory {
                    (
                        "move folder to trash?",
                        "this moves the folder and everything inside it to the system trash. other projects may use these files.",
                    )
                } else {
                    (
                        "move file to trash?",
                        "this moves the file to the system trash. other projects may use this file.",
                    )
                };
                let detail = theme::text(format!(
                    "{}\n\n{warning}",
                    hex_session::service::text::verbatim(path.display())
                ));
                let answer = window.prompt(
                    PromptLevel::Warning,
                    &theme::text(title),
                    Some(&detail),
                    &[
                        PromptButton::cancel(theme::text("cancel")),
                        PromptButton::new(theme::text("move to trash")),
                    ],
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    if answer.await == Ok(1) {
                        let _ = this.update(cx, |view, cx| {
                            if view.entry_target_current(&path, generation, action, cx) {
                                view.change_browser_entry(path, EntryChange::Trash(kind), cx);
                            } else {
                                view.browser.tree.status = Some(action.changed_message().into());
                                cx.notify();
                            }
                        });
                    }
                })
                .detach();
            }
        }
    }

    pub(super) fn change_browser_entry(
        &mut self,
        path: PathBuf,
        change: EntryChange,
        cx: &mut Context<Self>,
    ) {
        let files = self.protected_browser_files();
        let roots = self.protected_folder_roots();
        let generation = self.browser.scan_generation();
        self.browser.file_transfer_pending = true;
        self.browser.tree.status = None;
        let creating = matches!(change, EntryChange::Create(_));
        let folder = matches!(change, EntryChange::Trash(EntryKind::Directory));
        let item = match &change {
            EntryChange::Trash(kind) if *kind != EntryKind::Directory => "file",
            _ => "folder",
        };
        if !creating {
            self.cancel_browser_sample_playback();
        }
        #[cfg(test)]
        let environment = Arc::clone(&self.test_environment);
        cx.spawn(async move |this, cx| {
            let (path, result) = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _environment = environment;
                    let result = match change {
                        EntryChange::Create(destination) => {
                            std::fs::create_dir(&destination).map(|()| destination)
                        }
                        EntryChange::Trash(EntryKind::Directory) => {
                            hex_library::file_move::trash_folder(&path, files.paths().chain(roots))
                                .map(|()| path.clone())
                        }
                        EntryChange::Trash(_) => {
                            hex_library::file_move::trash_file(&path, files.paths())
                                .map(|()| path.clone())
                        }
                    };
                    (path, result)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.browser.file_transfer_pending = false;
                match result {
                    Ok(changed) => {
                        if creating {
                            if generation == view.browser.scan_generation()
                                && path != view.browser.directory
                            {
                                view.reveal_created_folder(&path, cx);
                            }
                        } else {
                            view.browser
                                .preview_cache
                                .retain(|key, _| !key.path.starts_with(&path));
                            if folder
                                && view
                                    .browser
                                    .source_preferences
                                    .project_stage(&path)
                                    .is_some()
                                && view
                                    .browser
                                    .source_preferences
                                    .set_project_stage(&path, None)
                                    .is_ok()
                            {
                                view.queue_browser_places_save(cx);
                            }
                        }
                        view.refresh_browser_tree(cx);
                        view.status = format!(
                            "{} · {}",
                            if creating {
                                "created folder"
                            } else if folder {
                                "moved folder to trash"
                            } else {
                                "moved file to trash"
                            },
                            hex_session::service::text::verbatim(changed.display())
                        );
                    }
                    Err(error) => {
                        view.browser.tree.status =
                            Some(if error.kind() == std::io::ErrorKind::AlreadyExists {
                                "a file or folder with that name already exists".into()
                            } else {
                                format!(
                                    "could not {} {item} · {error}",
                                    if creating { "create" } else { "trash" }
                                )
                            });
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn protected_folder_roots(&self) -> Vec<PathBuf> {
        self.folder_roots()
            .map(Path::to_owned)
            .chain([self.library_folder()])
            .collect()
    }
}
