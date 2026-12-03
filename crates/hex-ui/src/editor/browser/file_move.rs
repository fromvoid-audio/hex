//! Filesystem drop targets share the audio drag used by arrangement and sampler.
use super::*;
use std::path::Path;

/// Files without an audio-placement gesture use this browser-only payload.
#[derive(Clone)]
pub(super) struct FileDrag {
    pub(super) path: PathBuf,
    pub(super) generation: u64,
}

impl gpui::Render for FileDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        div()
            .px_1()
            .bg(rgb(theme::color(theme::PaletteRole::Surface)))
            .child(theme::text(drag_source_caption(EntryKind::Project, &name)))
    }
}

impl EditorView {
    pub(super) fn file_move_target(
        row: gpui::Stateful<Div>,
        directory: PathBuf,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        let entity = cx.entity();
        let target = directory.clone();
        let audio_target = directory.clone();
        row.can_drop(move |payload, window, cx| {
            let view = entity.read(cx);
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
            } else if let Some(file) = payload.downcast_ref::<FileDrag>() {
                (file.path.as_path(), Some(file.generation))
            } else {
                return false;
            };
            !window.modifiers().alt
                && !view.browser.file_move_pending
                && view.browser.samples.loaded
                && generation == Some(view.browser.scan_generation())
                && source.parent() != Some(target.as_path())
        })
        .drag_over::<FileDrag>(|style, _, _, _| {
            style.bg(rgb(theme::color(theme::PaletteRole::Hover)))
        })
        .drag_over::<drag::BrowserAudioDrag>(|style, _, _, _| {
            style.bg(rgb(theme::color(theme::PaletteRole::Hover)))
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

    fn move_browser_file(&mut self, source: &Path, directory: &Path, cx: &mut Context<Self>) {
        let entries = self.browser_visible_entries(cx);
        if !entries
            .iter()
            .any(|entry| entry.path == source && entry.kind != EntryKind::Directory)
            || !(self
                .browser
                .places
                .iter()
                .any(|place| place == directory && self.browser_place_visible(place))
                || entries
                    .iter()
                    .any(|entry| entry.path == directory && entry.kind == EntryKind::Directory))
        {
            return;
        }
        if self.state.as_ref().is_some_and(|state| {
            state.document_path.as_deref() == Some(source)
                || state.project.assets().any(|asset| {
                    asset.path() == source
                        || (asset.path().is_relative()
                            && state
                                .document_path
                                .as_deref()
                                .and_then(Path::parent)
                                .is_some_and(|root| root.join(asset.path()) == source))
                })
        }) {
            self.browser.tree.status =
                Some("could not move file · the open project uses this file".into());
            cx.notify();
            return;
        }
        self.browser.file_move_pending = true;
        let source = source.to_owned();
        let directory = directory.to_owned();
        #[cfg(test)]
        let environment = Arc::clone(&self.test_environment);
        cx.spawn(async move |this, cx| {
            let (source, result) = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _environment = environment;
                    let result = hex_library::file_move::move_file(&source, &directory);
                    (source, result)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.browser.file_move_pending = false;
                match result {
                    Ok(destination) => {
                        if hex_library::is_supported_audio_extension(source.extension()) {
                            view.relocate_catalog_file(&source, &destination);
                            view.browser
                                .preview_cache
                                .retain(|key, _| key.path != source && key.path != destination);
                        }
                        view.refresh_browser_tree(cx);
                        view.status = format!(
                            "moved file · {}",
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
                        view.browser.tree.status = Some(format!("could not move file · {reason}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
