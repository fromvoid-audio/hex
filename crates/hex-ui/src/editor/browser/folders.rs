//! Folder menus capture native paths and a listing generation. Resolve and
//! mutate filesystem entries only on the browser worker.
use super::super::context_menu::EditorContextAction;
use super::*;
use crate::context_menu::MenuItem;
use gpui::{PromptButton, PromptLevel};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) enum FolderAction {
    New,
    Rename,
    Trash,
}

pub(super) enum FolderChange {
    Create(PathBuf),
    Trash,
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

    pub(super) fn folder_target_current(
        &self,
        path: &Path,
        generation: u64,
        create: bool,
        cx: &App,
    ) -> bool {
        !self.folder_edit_busy()
            && self.browser.scan_generation() == generation
            && !self.browser_place_unavailable()
            && ((create && self.current_folder_target() == Some(path))
                || ((create || self.can_edit_folder(path))
                    && self
                        .browser_visible_entries(cx)
                        .iter()
                        .any(|entry| entry.path == path && entry.kind == EntryKind::Directory)))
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
        self.append_folder_actions(&path);
    }

    pub(super) fn append_folder_actions(&mut self, path: &Path) {
        if self.folder_edit_busy() {
            return;
        }
        let generation = self.browser.scan_generation();
        let editable = self.can_edit_folder(path);
        let Some(menu) = self.interaction.context_menu.as_mut() else {
            return;
        };
        for (label, action) in [
            ("new folder…", FolderAction::New),
            ("rename…", FolderAction::Rename),
            ("move to trash…", FolderAction::Trash),
        ] {
            if action == FolderAction::New || editable {
                menu.items.push(MenuItem {
                    label,
                    swatch: None,
                    checked: false,
                    action: EditorContextAction::BrowserFolder(action, path.to_owned(), generation),
                });
            }
        }
    }

    pub(in crate::editor) fn browser_folder_action(
        &mut self,
        action: FolderAction,
        path: PathBuf,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.folder_target_current(&path, generation, action == FolderAction::New, cx) {
            self.browser.tree.status = Some("folder changed · choose it again".into());
            cx.notify();
            return;
        }
        match action {
            FolderAction::New => self.begin_new_folder(path, window, cx),
            FolderAction::Rename => {
                let entries = self.browser_visible_entries(cx);
                if let Some(entry) = entries
                    .iter()
                    .find(|entry| entry.path == path && entry.kind == EntryKind::Directory)
                {
                    self.begin_file_rename(entry, window, cx);
                }
            }
            FolderAction::Trash => {
                let detail = theme::text(format!(
                    "{}\n\nthis moves the folder and everything inside it to the system trash. other projects may use these files.",
                    hex_session::service::text::verbatim(path.display())
                ));
                let answer = window.prompt(
                    PromptLevel::Warning,
                    &theme::text("move folder to trash?"),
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
                            if view.folder_target_current(&path, generation, false, cx) {
                                view.change_folder(path, FolderChange::Trash, cx);
                            } else {
                                view.browser.tree.status =
                                    Some("folder changed · choose it again".into());
                                cx.notify();
                            }
                        });
                    }
                })
                .detach();
            }
        }
    }

    pub(super) fn change_folder(
        &mut self,
        path: PathBuf,
        change: FolderChange,
        cx: &mut Context<Self>,
    ) {
        let files = self.protected_browser_files();
        let roots = self.protected_folder_roots();
        let generation = self.browser.scan_generation();
        self.browser.file_transfer_pending = true;
        self.browser.tree.status = None;
        let creating = matches!(change, FolderChange::Create(_));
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
                        FolderChange::Create(destination) => {
                            std::fs::create_dir(&destination).map(|()| destination)
                        }
                        FolderChange::Trash => {
                            hex_library::file_move::trash_folder(&path, files.paths().chain(roots))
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
                            if view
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
                            } else {
                                "moved folder to trash"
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
                                    "could not {} folder · {error}",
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
