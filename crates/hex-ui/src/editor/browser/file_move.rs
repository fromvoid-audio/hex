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

    pub(super) fn file_drop_target(
        row: gpui::Stateful<Div>,
        directory: PathBuf,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        let entity = cx.entity();
        let target = directory.clone();
        let preset_target = directory.clone();
        let audio_target = directory.clone();
        let copy_target = directory.clone();
        row.can_drop(move |payload, window, cx| {
            let view = entity.read(cx);
            if view.browser.file_transfer_pending || view.browser.collecting_samples {
                return false;
            }
            if let Some(clip) = payload.downcast_ref::<drag::ClipDrag>() {
                return view.can_collect_arrangement_sample(clip);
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
        .drag_over::<drag::BrowserAudioDrag>(|style, _, _, cx| {
            style.bg(rgb(theme::color_in(cx, theme::PaletteRole::Hover)))
        })
        .drag_over::<drag::ClipDrag>(|style, _, _, cx| {
            style.bg(rgb(theme::color_in(cx, theme::PaletteRole::Hover)))
        })
        .on_drop(cx.listener(move |view, clip: &drag::ClipDrag, _, cx| {
            view.collect_arrangement_samples(clip, &copy_target, cx);
        }))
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

    fn can_collect_arrangement_sample(&self, clip: &drag::ClipDrag) -> bool {
        self.mode == EditorMode::Arrangement
            && self.persistence.bounce_control.is_none()
            && matches!(clip.position, drag::ClipPosition::Audio { .. })
            && self
                .interaction
                .active_clip_drag
                .as_ref()
                .is_some_and(|active| Rc::ptr_eq(&active.group, &clip.group))
    }

    fn collect_arrangement_samples(
        &mut self,
        clip: &drag::ClipDrag,
        directory: &Path,
        cx: &mut Context<Self>,
    ) {
        if self.browser.file_transfer_pending
            || !self.can_collect_arrangement_sample(clip)
            || !self.drag_start_is_current(clip)
            || !self.browser_has_drop_directory(directory, &self.browser_visible_entries(cx))
        {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let revision = state.revision;
        let clips: Vec<_> = clip
            .group
            .borrow()
            .ids
            .iter()
            .copied()
            .filter(|&id| state.project.clip(id).is_some())
            .collect();
        self.retire_active_clip_drag();
        if clips.is_empty() {
            return;
        }

        let control = hex_session::service::ExportControl::default();
        if self.enqueue(hex_session::service::Request::CollectBouncedSamples {
            project_generation: self.project_generation,
            revision,
            clips,
            directory: directory.to_owned(),
            control: control.clone(),
        }) {
            self.persistence.bounce_fraction = 0.0;
            self.persistence.bounce_progress_revision = 0;
            self.persistence.bounce_control = Some(control);
            self.browser.collecting_samples = true;
            self.status = "bouncing samples".into();
            self.error = None;
        }
        cx.notify();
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

    fn browser_has_drop_directory(
        &self,
        directory: &Path,
        entries: &[hex_library::LibraryEntry],
    ) -> bool {
        (matches!(self.browser.section, BrowserSection::Place(_))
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
        if !entries
            .iter()
            .any(|entry| entry.path == source && entry.kind != EntryKind::Directory)
            || !self.browser_has_drop_directory(directory, &entries)
        {
            return;
        }
        let Some(name) = source.file_name() else {
            return;
        };
        self.transfer_browser_entry(source, directory.join(name), false, cx);
    }

    pub(super) fn transfer_browser_entry(
        &mut self,
        source: &Path,
        destination: PathBuf,
        folder: bool,
        cx: &mut Context<Self>,
    ) {
        let files = self.protected_browser_files();
        self.browser.file_transfer_pending = true;
        let source = source.to_owned();
        #[cfg(test)]
        let environment = Arc::clone(&self.test_environment);
        cx.spawn(async move |this, cx| {
            let (source, result) = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _environment = environment;
                    let protected = files.paths();
                    let result = if folder {
                        hex_session::service::rename_project_folder(&source, destination, protected)
                    } else {
                        hex_library::file_move::move_file_to(&source, destination, protected)
                    };
                    (source, result)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.browser.file_transfer_pending = false;
                match result {
                    Ok(destination) => {
                        if folder {
                            view.relocate_project_stage(&source, &destination, cx);
                            view.browser
                                .preview_cache
                                .retain(|key, _| !key.path.starts_with(&source));
                        } else if hex_library::is_supported_audio_extension(source.extension()) {
                            view.relocate_catalog_file(&source, &destination);
                            view.browser
                                .preview_cache
                                .retain(|key, _| key.path != source && key.path != destination);
                        }
                        view.refresh_browser_tree(cx);
                        view.status = format!(
                            "{} · {}",
                            if folder {
                                "renamed project folder"
                            } else {
                                "moved file"
                            },
                            hex_session::service::text::verbatim(destination.display())
                        );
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
                        let action = if folder {
                            "rename project folder"
                        } else {
                            "move file"
                        };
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
