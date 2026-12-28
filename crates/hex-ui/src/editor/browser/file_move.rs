//! Browser folders accept browser file moves and copies of Arrangement clips and device presets.
use super::*;
use std::path::Path;

/// Files without an audio-placement gesture use this browser-only payload.
#[derive(Clone)]
pub(super) struct FileDrag {
    pub(super) path: PathBuf,
    pub(super) generation: u64,
}

impl gpui::Render for FileDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        div()
            .px_1()
            .bg(rgb(theme::color_in(cx, theme::PaletteRole::Surface)))
            .child(theme::text(drag_source_caption(EntryKind::Project, &name)))
    }
}

/// Capture references on the UI thread, resolve paths only on the file worker.
pub(super) struct ProtectedFiles {
    project: Option<Arc<hex_project::Project>>,
    document: Option<PathBuf>,
}

impl ProtectedFiles {
    pub(super) fn paths(&self) -> impl Iterator<Item = PathBuf> + '_ {
        let base = self
            .document
            .as_deref()
            .and_then(Path::parent)
            .unwrap_or(Path::new(""));
        self.document.iter().cloned().chain(
            self.project
                .iter()
                .flat_map(|project| project.assets())
                .map(move |asset| base.join(asset.path())),
        )
    }
}

impl EditorView {
    pub(super) fn protected_browser_files(&self) -> ProtectedFiles {
        ProtectedFiles {
            project: self.state.as_ref().map(|state| Arc::clone(&state.project)),
            document: self
                .state
                .as_ref()
                .and_then(|state| state.document_path.clone()),
        }
    }

    /// Only folder rows move a dragged folder. The Places sidebar owns its
    /// folder drop gesture for bookmarks, including drops on a place row.
    pub(super) fn folder_row_drop_target(
        &self,
        row: gpui::Stateful<Div>,
        directory: PathBuf,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        self.file_drop_target(row, directory.clone(), cx)
            .drag_over::<folder_places::FolderDrag>(|style, _, _, cx| {
                style.bg(rgb(theme::color_in(cx, theme::PaletteRole::Hover)))
            })
            .on_drop(
                cx.listener(move |view, folder: &folder_places::FolderDrag, _, cx| {
                    if view.folder_drag_current(folder, cx) {
                        view.move_browser_file(&folder.path, &directory, cx);
                    }
                }),
            )
    }

    pub(super) fn file_drop_target(
        &self,
        row: gpui::Stateful<Div>,
        directory: PathBuf,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        let entity = cx.entity();
        let target = directory.clone();
        let preset_target = directory.clone();
        let audio_target = directory.clone();
        let saved_target = directory.clone();
        let batch_target = directory.clone();
        let row = self.library_drop_target(row, directory.clone(), cx);
        row.can_drop(move |payload, window, cx| {
            let view = entity.read(cx);
            if view.folder_edit_busy() {
                return false;
            }
            if let Some(clip) = payload.downcast_ref::<drag::ClipDrag>() {
                return view.can_save_arrangement_clip(clip);
            }
            if let Some(clip) =
                payload.downcast_ref::<super::super::console_clip_drag::ConsoleClipDrag>()
            {
                return view.session_grid.active_clip_drag == Some(*clip);
            }
            if let Some(batch) = payload.downcast_ref::<BrowserAudioBatch>() {
                return !window.modifiers().alt
                    && view.browser.samples.loaded
                    && batch.current_paths(view).is_some_and(|paths| {
                        paths
                            .iter()
                            .all(|path| path.parent() != Some(target.as_path()))
                    });
            }
            let (source, generation) = if let Some(audio) =
                payload.downcast_ref::<drag::BrowserAudioDrag>()
            {
                if audio.project_asset.is_some()
                    || !view
                        .browser
                        .active_audio_drag
                        .as_ref()
                        .is_some_and(|active| Rc::ptr_eq(&active.destination, &audio.destination))
                {
                    return false;
                }
                (audio.path.as_path(), audio.browser_generation)
            } else if let Some(device) = payload.downcast_ref::<drag::NativeDeviceDrag>() {
                let drag::NativeDeviceDragSource::Preset { path, generation } = &device.source
                else {
                    return view.dragged_preset_target(device).is_some();
                };
                if !view
                    .device_panel
                    .active_native_drag
                    .as_ref()
                    .is_some_and(|active| Rc::ptr_eq(&active.destination, &device.destination))
                {
                    return false;
                }
                (path.as_path(), Some(*generation))
            } else if let Some(file) = payload.downcast_ref::<FileDrag>() {
                (file.path.as_path(), Some(file.generation))
            } else if let Some(item) = payload.downcast_ref::<LibraryDrag>() {
                (item.path.as_path(), Some(item.scan))
            } else if let Some(folder) = payload.downcast_ref::<folder_places::FolderDrag>() {
                return !window.modifiers().alt
                    && view.browser.samples.loaded
                    && !target.starts_with(&folder.path)
                    && folder.path.parent() != Some(target.as_path())
                    && view.can_edit_folder(&folder.path)
                    && view.folder_drag_current(folder, cx);
            } else {
                return false;
            };
            !window.modifiers().alt
                && view.browser.samples.loaded
                && generation == Some(view.browser.scan_generation())
                && source.parent() != Some(target.as_path())
        })
        .drag_over::<drag::NativeDeviceDrag>(|style, _, _, cx| {
            style.bg(rgb(theme::color_in(cx, theme::PaletteRole::Hover)))
        })
        .on_drop(
            cx.listener(move |view, drag: &drag::NativeDeviceDrag, window, cx| {
                let target = view.dragged_preset_target(drag);
                view.clear_native_device_drag(drag);
                if let drag::NativeDeviceDragSource::Preset { path, .. } = &drag.source {
                    view.move_browser_file(path, &preset_target, cx);
                } else if let Some(target) = target
                    && view.browser_has_drop_directory(
                        &preset_target,
                        &view.browser_visible_entries(cx),
                    )
                {
                    view.save_device_preset_in(target, &preset_target, window, cx);
                }
                cx.notify();
            }),
        )
        .drag_over::<FileDrag>(|style, _, _, cx| {
            style.bg(rgb(theme::color_in(cx, theme::PaletteRole::Hover)))
        })
        .drag_over::<LibraryDrag>(|style, _, _, cx| {
            style.bg(rgb(theme::color_in(cx, theme::PaletteRole::Hover)))
        })
        .on_drop(cx.listener(move |view, item: &LibraryDrag, _, cx| {
            view.move_browser_file(&item.path, &saved_target, cx);
        }))
        .drag_over::<BrowserAudioBatch>(|style, _, _, cx| {
            style.bg(rgb(theme::color_in(cx, theme::PaletteRole::Hover)))
        })
        .on_drop(cx.listener(move |view, batch: &BrowserAudioBatch, _, cx| {
            if let Some(paths) = batch.current_paths(view) {
                view.move_browser_samples(paths, &batch_target, cx);
            }
        }))
        .drag_over::<drag::BrowserAudioDrag>(|style, _, _, cx| {
            style.bg(rgb(theme::color_in(cx, theme::PaletteRole::Hover)))
        })
        .on_drop(
            cx.listener(move |view, audio: &drag::BrowserAudioDrag, _, cx| {
                view.clear_browser_audio_drag(audio);
                view.move_browser_file(&audio.path, &audio_target, cx);
            }),
        )
        .on_drop(cx.listener(move |view, file: &FileDrag, _, cx| {
            view.move_browser_file(&file.path, &directory, cx);
        }))
    }

    pub(super) fn can_save_arrangement_clip(&self, clip: &drag::ClipDrag) -> bool {
        self.mode == EditorMode::Arrangement
            && self.persistence.bounce_control.is_none()
            && self
                .interaction
                .active_clip_drag
                .as_ref()
                .is_some_and(|active| Rc::ptr_eq(&active.group, &clip.group))
    }

    pub(in crate::editor) fn finish_browser_sample_bounce(
        &mut self,
        completed: &hex_session::service::ExportControl,
        cx: &mut Context<Self>,
    ) {
        if self.browser.collecting_samples
            && self
                .persistence
                .bounce_control
                .as_ref()
                .is_some_and(|job| job.same_job(completed))
        {
            self.browser.collecting_samples = false;
            self.refresh_browser_tree(cx);
        }
    }

    pub(super) fn browser_has_drop_directory(
        &self,
        directory: &Path,
        entries: &[hex_library::LibraryEntry],
    ) -> bool {
        directory == self.library_folder()
            || (matches!(self.browser.section, BrowserSection::Place(_))
                && directory == self.browser.directory
                && !self.browser_place_unavailable())
            || self
                .browser
                .places
                .iter()
                .any(|place| place == directory && self.browser_place_visible(place))
            || entries
                .iter()
                .any(|entry| entry.path == directory && entry.kind == EntryKind::Directory)
    }

    fn move_browser_file(&mut self, source: &Path, directory: &Path, cx: &mut Context<Self>) {
        let entries = self.browser_visible_entries(cx);
        let Some(entry) = entries.iter().find(|entry| entry.path == source) else {
            return;
        };
        let folder = entry.kind == EntryKind::Directory;
        if self.folder_edit_busy()
            || (folder && (!self.can_edit_folder(source) || directory.starts_with(source)))
            || !self.browser_has_drop_directory(directory, &entries)
        {
            return;
        }
        let Some(name) = source.file_name() else {
            return;
        };
        self.transfer_browser_entry(source, directory.join(name), folder, cx);
    }

    fn move_browser_samples(
        &mut self,
        paths: &[PathBuf],
        directory: &Path,
        cx: &mut Context<Self>,
    ) {
        let entries = self.browser_visible_entries(cx);
        if self.folder_edit_busy()
            || paths.is_empty()
            || !self.browser_has_drop_directory(directory, &entries)
        {
            return;
        }
        let visible: std::collections::HashSet<_> = entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::WaveAudio)
            .map(|entry| &entry.path)
            .collect();
        let mut moves = Vec::with_capacity(paths.len());
        for path in paths {
            let Some(name) = path.file_name().filter(|_| visible.contains(path)) else {
                return;
            };
            moves.push((path.clone(), directory.join(name)));
        }
        self.transfer_browser_entries(moves, false, cx);
    }

    pub(super) fn transfer_browser_entry(
        &mut self,
        source: &Path,
        destination: PathBuf,
        folder: bool,
        cx: &mut Context<Self>,
    ) {
        self.transfer_browser_entries(vec![(source.to_owned(), destination)], folder, cx);
    }

    fn transfer_browser_entries(
        &mut self,
        moves: Vec<(PathBuf, PathBuf)>,
        folder: bool,
        cx: &mut Context<Self>,
    ) {
        let files = self.protected_browser_files();
        let roots = folder.then(|| self.protected_folder_roots());
        self.browser.file_transfer_pending = true;
        self.browser.tree.status = None;
        self.cancel_browser_sample_playback();
        #[cfg(test)]
        let environment = Arc::clone(&self.test_environment);
        cx.spawn(async move |this, cx| {
            let (moves, result) = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _environment = environment;
                    let result = transfer_entries(&moves, files, roots);
                    (moves, result)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.browser.file_transfer_pending = false;
                match result {
                    Ok(()) => {
                        for (source, destination) in &moves {
                            if folder {
                                view.relocate_project_stage(source, destination, cx);
                            }
                            if folder
                                || hex_library::is_supported_audio_extension(source.extension())
                            {
                                view.relocate_catalog_entry(source, destination, folder);
                            }
                            view.browser.preview_cache.retain(|key, _| {
                                !key.path.starts_with(source) && !key.path.starts_with(destination)
                            });
                        }
                        view.refresh_browser_tree(cx);
                        view.status = if let [(source, destination)] = moves.as_slice() {
                            let verb = if source.parent() == destination.parent() {
                                "renamed"
                            } else {
                                "moved"
                            };
                            let kind = if folder { "folder" } else { "file" };
                            format!(
                                "{verb} {kind} · {}",
                                hex_session::service::text::verbatim(destination.display())
                            )
                        } else {
                            format!("moved {} files", moves.len())
                        };
                    }
                    Err(error) => {
                        let reason = match error.kind() {
                            std::io::ErrorKind::AlreadyExists => {
                                "a file with that name already exists".to_owned()
                            }
                            std::io::ErrorKind::CrossesDevices => {
                                "choose a folder on the same volume".to_owned()
                            }
                            _ => error.to_string().to_lowercase(),
                        };
                        let action = if folder { "move folder" } else { "move file" };
                        view.browser.tree.status = Some(format!("could not {action} · {reason}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn transfer_entries(
    moves: &[(PathBuf, PathBuf)],
    files: ProtectedFiles,
    folder_roots: Option<Vec<PathBuf>>,
) -> std::io::Result<()> {
    let [(source, destination)] = moves else {
        return hex_library::file_move::move_files(moves, files.paths());
    };
    if let Some(roots) = folder_roots {
        let protected = files.paths().chain(roots);
        if hex_session::service::is_project_folder(source)? {
            hex_session::service::rename_project_folder(source, destination.clone(), protected)?;
        } else {
            hex_library::file_move::rename_folder(source, destination.clone(), protected)?;
        }
    } else {
        if hex_session::service::LibraryItemKind::from_path(source).is_some()
            && let Some(parent) = destination.parent()
            && source.parent() != Some(parent)
        {
            hex_library::file_move::check_unreferenced_file(source, files.paths())?;
            if destination.try_exists()? {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            hex_session::service::collect_library_item_media(source, parent)?;
        }
        hex_library::file_move::move_file_to(source, destination.clone(), files.paths())?;
    }
    Ok(())
}
