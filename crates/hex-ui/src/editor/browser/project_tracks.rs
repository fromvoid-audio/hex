//! One shared, read-only project image per expansion. Virtual track rows
//! never participate in file selection, file moves, or opening a document.
use super::*;
use hex_session::service::{SavedTrack, TrackClipboardAction, saved_project_tracks};

pub(super) struct Expansion {
    path: PathBuf,
    parent: Cell<usize>,
    result: Option<Result<Vec<SavedTrack>, String>>,
    _load: gpui::Task<()>,
}

impl Expansion {
    pub(super) fn matches(&self, path: &std::path::Path) -> bool {
        self.path == path
    }

    fn tracks(&self) -> Option<&[SavedTrack]> {
        self.result.as_ref()?.as_ref().ok().map(Vec::as_slice)
    }
}

#[derive(Clone)]
pub(in crate::editor) struct SavedTrackDrag {
    track: SavedTrack,
    generation: u64,
    revision: u64,
    pub(in crate::editor) line: Rc<Cell<Option<f32>>>,
}

impl Render for SavedTrackDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_1()
            .bg(rgb(theme::color_in(cx, theme::PaletteRole::Surface)))
            .child(theme::text(hex_session::service::text::verbatim(
                self.track.name(),
            )))
    }
}

impl EditorView {
    pub(super) fn toggle_saved_tracks(
        &mut self,
        index: usize,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if self.browser.section != BrowserSection::Projects {
            return;
        }
        let Some(parent) = self.painted_browser_file_index(index, &path, EntryKind::Project, cx)
        else {
            return;
        };
        // Dropping the previous foreground task cancels delivery even if the
        // same path is immediately reopened while the disk read finishes.
        if self
            .browser
            .expansion
            .take()
            .is_some_and(|open| open.matches(&path))
        {
            cx.notify();
            return;
        }
        let source = path.clone();
        let load = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { saved_project_tracks(source) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if let Some(open) = &mut view.browser.expansion {
                    open.result = Some(result);
                    cx.notify();
                }
            });
        });
        self.browser.expansion = Some(Expansion {
            path,
            parent: Cell::new(parent),
            result: None,
            _load: load,
        });
        cx.notify();
    }

    pub(super) fn saved_rows(&self, entries: &[LibraryEntry]) -> std::ops::Range<usize> {
        let Some(open) = &self.browser.expansion else {
            return 0..0;
        };
        // Recheck the cached index by path when filtering or expanding folders.
        if !entries
            .get(open.parent.get())
            .is_some_and(|entry| open.matches(&entry.path))
        {
            let Some(parent) = entries.iter().position(|entry| open.matches(&entry.path)) else {
                return 0..0;
            };
            open.parent.set(parent);
        }
        let start = open.parent.get() + 1;
        start..start + open.tracks().map_or(1, |tracks| tracks.len().max(1))
    }

    pub(super) fn saved_track_row(
        &self,
        index: usize,
        cx: &Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let open = self.browser.expansion.as_ref()?;
        let track = open.tracks().and_then(|tracks| tracks.get(index));
        let label = match (&open.result, track) {
            (_, Some(track)) => hex_session::service::text::verbatim(track.name()),
            (None, _) => "loading tracks…".to_owned(),
            (Some(Err(error)), _) => format!("cannot read project · {error}"),
            _ => "no tracks".to_owned(),
        };
        let depth = self.browser.tree.depth(&open.path) + 1 + track.map_or(0, SavedTrack::depth);
        let theme = theme::ActiveTheme::get(cx);
        let row = result_row(theme, false)
            .id(("saved-track", index))
            .debug_selector(move || format!("saved-track-{index}"))
            .pl(px((depth as f32 * 12.0).min(96.0) + 16.0))
            .when(track.is_some(), |row| {
                row.child(
                    result_icon(theme, false, "icons/browser-place/track.svg")
                        .debug_selector(move || format!("saved-track-icon-{index}")),
                )
            })
            .child(result_label(theme, &label, false, theme::PaletteRole::Text));
        let (Some(track), Some(state)) = (track, &self.state) else {
            return Some(row);
        };
        let payload = SavedTrackDrag {
            track: track.clone(),
            generation: self.project_generation,
            revision: state.revision,
            line: Rc::default(),
        };
        let editor = cx.entity();
        Some(row.on_drag(payload, move |drag, _, _, cx| {
            editor.update(cx, |view, _| {
                view.browser.saved_line = Rc::downgrade(&drag.line)
            });
            cx.new(|_| drag.clone())
        }))
    }

    pub(in crate::editor) fn drop_saved_track(
        &mut self,
        drag: &SavedTrackDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((destination, _)) = self.saved_track_target(window.mouse_position()) {
            let before = destination.before;
            let source = if before.is_none() && destination.parent_group.is_some() {
                drag.track
                    .clone()
                    .at_library_drop(destination.parent_group, hex_project::BeatTime::ZERO)
            } else {
                drag.track.clone()
            };
            self.start_track_clipboard(
                drag.generation,
                drag.revision,
                TrackClipboardAction::Import { source, before },
            );
            self.focus.focus(window);
        }
        drag.line.set(None);
        cx.notify();
    }
}
