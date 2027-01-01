//! Editable browser files. Track headers are captured pointer gestures, so
//! their hit regions come from the same clipped rows as ordinary clip drops.
use super::*;
use crate::editor::console_clip_drag::ConsoleClipDrag;
use gpui::{Pixels, Point, Stateful};
use hex_project::{BeatTime, ClipId, TrackId};
use hex_session::service::{
    LibraryClipPreview, LibraryItemKind, SavedTrack, TrackClipboardAction, saved_project_tracks,
};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct LibraryTarget {
    pub(super) existing: Option<TrackId>,
    before: Option<TrackId>,
    pub(super) beat: BeatTime,
    pub(super) line: Option<f32>,
}

#[derive(Default)]
pub(super) struct ClipHover {
    pub(super) target: Cell<Option<LibraryTarget>>,
    pub(super) loaded: RefCell<Option<(SavedTrack, Box<LibraryClipPreview>)>>,
}

fn read_library_item(path: PathBuf) -> Result<SavedTrack, String> {
    saved_project_tracks(path)?
        .into_iter()
        .next()
        .ok_or_else(|| "empty library item".to_owned())
}

enum LibrarySave {
    Editable {
        track: TrackId,
        clip: Option<ClipId>,
    },
    Bounce(Vec<ClipId>),
}

#[derive(Clone)]
pub(in crate::editor) struct LibraryDrag {
    pub(super) path: PathBuf,
    pub(super) scan: u64,
    generation: u64,
    revision: u64,
    line: Rc<Cell<Option<f32>>>,
    pub(super) hover: Rc<ClipHover>,
}

impl Render for LibraryDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.hover.target.get().is_some() && self.hover.loaded.borrow().is_some() {
            return div();
        }
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        div()
            .px_1()
            .bg(rgb(theme::color_in(cx, theme::PaletteRole::Surface)))
            .child(theme::text(drag_source_caption(
                EntryKind::LibraryItem,
                &name,
            )))
    }
}

impl EditorView {
    pub(super) fn library_folder(&self) -> PathBuf {
        self.browser
            .home
            .join("Documents")
            .join("hex")
            .join("library")
    }

    pub(super) fn library_drop_target(
        &self,
        row: Stateful<Div>,
        directory: PathBuf,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let owner = cx.entity();
        let target = directory.clone();
        let console = directory.clone();
        let pointer = self.sidechain_drag().map(|(_, point)| point);
        row.relative()
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let mask = window.content_mask().bounds;
                        if !mask.intersects(&bounds) {
                            return false;
                        }
                        let rect = bounds.intersect(&mask);
                        owner.update(cx, |view, _| {
                            view.browser.library_targets.push((rect, target))
                        });
                        pointer.is_some_and(|point| rect.contains(&point))
                    },
                    |bounds, over, window, cx| {
                        if over {
                            window.paint_quad(gpui::outline(
                                bounds,
                                rgb(theme::color_in(cx, theme::PaletteRole::Primary)),
                                gpui::BorderStyle::Solid,
                            ));
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .drag_over::<drag::ClipDrag>(|style, _, _, cx| {
                style.bg(rgb(theme::color_in(cx, theme::PaletteRole::Hover)))
            })
            .drag_over::<ConsoleClipDrag>(|style, _, _, cx| {
                style.bg(rgb(theme::color_in(cx, theme::PaletteRole::Hover)))
            })
            .on_drop(cx.listener(move |view, clip: &drag::ClipDrag, window, cx| {
                view.collect_arrangement_samples(clip, &directory, window.modifiers().alt, cx);
                cx.stop_propagation();
            }))
            .on_drop(cx.listener(move |view, clip: &ConsoleClipDrag, _, cx| {
                if view.session_grid.active_clip_drag == Some(*clip)
                    && clip.generation == view.project_generation
                    && view
                        .state
                        .as_ref()
                        .is_some_and(|s| s.revision == clip.revision)
                    && view.browser_has_drop_directory(&console, &view.browser_visible_entries(cx))
                {
                    view.session_grid.active_clip_drag = None;
                    view.session_grid.clip_drag_preview = None;
                    view.save_to_library(
                        LibrarySave::Editable {
                            track: clip.source_track,
                            clip: Some(clip.clip),
                        },
                        console.clone(),
                        cx,
                    );
                }
                cx.stop_propagation();
            }))
    }

    pub(in crate::editor) fn drop_track_on_library(
        &mut self,
        track: TrackId,
        generation: u64,
        revision: u64,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        if generation != self.project_generation
            || !self.browser.open
            || self.state.as_ref().is_none_or(|s| s.revision != revision)
        {
            return false;
        }
        // A folder row inside the results pane wins over the pane itself.
        let Some((_, directory)) = self
            .browser
            .library_targets
            .iter()
            .filter(|(rect, _)| rect.contains(&position))
            .min_by(|(a, _), (b, _)| f32::from(a.size.height).total_cmp(&f32::from(b.size.height)))
        else {
            return false;
        };
        if self.browser_has_drop_directory(directory, &self.browser_visible_entries(cx)) {
            self.save_to_library(
                LibrarySave::Editable { track, clip: None },
                directory.clone(),
                cx,
            );
        }
        true
    }

    pub(super) fn collect_arrangement_samples(
        &mut self,
        clip: &drag::ClipDrag,
        directory: &std::path::Path,
        bounce: bool,
        cx: &mut Context<Self>,
    ) {
        if self.browser.file_transfer_pending
            || !self.can_save_arrangement_clip(clip)
            || !self.drag_start_is_current(clip)
            || !self.browser_has_drop_directory(directory, &self.browser_visible_entries(cx))
        {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let save = if bounce && matches!(clip.position, drag::ClipPosition::Audio { .. }) {
            let clips: Vec<_> = clip
                .group
                .borrow()
                .ids
                .iter()
                .copied()
                .filter(|&id| state.project.clip(id).is_some())
                .collect();
            if clips.is_empty() {
                self.retire_active_clip_drag();
                return;
            }
            LibrarySave::Bounce(clips)
        } else {
            LibrarySave::Editable {
                track: clip.source_track,
                clip: Some(clip.clip),
            }
        };
        self.retire_active_clip_drag();
        self.save_to_library(save, directory.to_path_buf(), cx);
    }

    fn save_to_library(&mut self, save: LibrarySave, directory: PathBuf, cx: &mut Context<Self>) {
        if self.browser.file_transfer_pending
            || self.browser.collecting_samples
            || self.persistence.bounce_control.is_some()
        {
            return;
        }
        let Some(state) = &self.state else {
            return;
        };
        let revision = state.revision;
        let generation = self.project_generation;
        let prepare = directory == self.library_folder();
        self.browser.collecting_samples = true;
        self.status = match save {
            LibrarySave::Editable { .. } => "saving to library",
            LibrarySave::Bounce(_) => "bouncing samples",
        }
        .into();
        self.error = None;
        cx.spawn(async move |this, cx| {
            let folder = if prepare {
                cx.background_executor()
                    .spawn(async move { std::fs::create_dir_all(&directory).map(|()| directory) })
                    .await
            } else {
                Ok(directory)
            };
            let _ = this.update(cx, |view, cx| {
                view.browser.collecting_samples = false;
                let directory = match folder {
                    Ok(dir) => dir,
                    Err(e) => {
                        view.error = Some(format!("could not create library folder · {e}").into());
                        cx.notify();
                        return;
                    }
                };
                if generation != view.project_generation
                    || view.persistence.bounce_control.is_some()
                    || view.state.as_ref().is_none_or(|s| s.revision != revision)
                {
                    view.status = "library save cancelled · project changed".into();
                    cx.notify();
                    return;
                }
                let control = hex_session::service::ExportControl::default();
                let request = match save {
                    LibrarySave::Editable { track, clip } => Request::SaveLibraryItem {
                        project_generation: generation,
                        revision,
                        track,
                        clip,
                        directory,
                        control: control.clone(),
                    },
                    LibrarySave::Bounce(clips) => Request::CollectBouncedSamples {
                        project_generation: generation,
                        revision,
                        clips,
                        directory,
                        control: control.clone(),
                    },
                };
                if view.enqueue(request) {
                    view.persistence.bounce_fraction = 0.;
                    view.persistence.bounce_progress_revision = 0;
                    view.persistence.bounce_control = Some(control);
                    view.browser.collecting_samples = true;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn library_drag_row(
        &self,
        row: Stateful<Div>,
        path: PathBuf,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let Some(state) = &self.state else {
            return row;
        };
        let payload = LibraryDrag {
            path,
            scan: self.browser.scan_generation(),
            generation: self.project_generation,
            revision: state.revision,
            line: Rc::default(),
            hover: Rc::default(),
        };
        let entity = cx.entity();
        row.on_drag(payload, move |drag, _, _, cx| {
            entity.update(cx, |view, cx| {
                view.browser.saved_line = Rc::downgrade(&drag.line);
                if LibraryItemKind::from_path(&drag.path) != Some(LibraryItemKind::Clip) {
                    return;
                }
                let Some(state) = &view.state else { return };
                let tempo = state.project.shared_tempo_map();
                let path = drag.path.clone();
                let hover = Rc::downgrade(&drag.hover);
                view.browser.saved_clip = Some(drag.clone());
                cx.spawn(async move |this, cx| {
                    let loaded = cx
                        .background_executor()
                        .spawn(async move {
                            let source = read_library_item(path).ok()?;
                            let preview = source.clip_preview(&tempo)?;
                            Some((source, Box::new(preview)))
                        })
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        if let Some(hover) = hover.upgrade()
                            && view
                                .browser
                                .saved_clip
                                .as_ref()
                                .is_some_and(|active| Rc::ptr_eq(&active.hover, &hover))
                        {
                            hover.loaded.replace(loaded);
                            cx.notify();
                        }
                    });
                })
                .detach();
            });
            cx.new(|_| drag.clone())
        })
    }

    pub(super) fn library_drag_current(&self, drag: &LibraryDrag) -> bool {
        self.mode == EditorMode::Arrangement
            && drag.scan == self.browser.scan_generation()
            && drag.generation == self.project_generation
            && self
                .state
                .as_ref()
                .is_some_and(|state| state.revision == drag.revision)
            && !self.browser_place_unavailable()
    }

    fn library_target(
        &self,
        drag: &LibraryDrag,
        p: Point<Pixels>,
        secondary: bool,
    ) -> Option<LibraryTarget> {
        if !self.library_drag_current(drag) {
            return None;
        }
        let state = self.state.as_ref()?;
        let (x, y) = (f32::from(p.x), f32::from(p.y));
        let timeline = self.painted_arrangement_timeline()?;
        let header = self
            .painted_arrangement_header_column()
            .is_some_and(|h| x >= h.left && x < h.left + h.width);
        let (before, existing, line) = if let Some((before, _, line)) = self
            .painted_track_insertion_target(x, y)
            .or_else(|| self.painted_header_track_insertion_target(x, y))
        {
            (before, None, Some(line))
        } else if let Some((track, lane)) =
            self.hovered_track_drop_target(if header { timeline.left } else { x }, y)
        {
            (
                None,
                Some(track),
                state
                    .project
                    .track(track)?
                    .is_group()
                    .then_some(lane.top + lane.height),
            )
        } else {
            return None;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        let beat = if header {
            BeatTime::ZERO
        } else {
            let frame = drag::browser_start(
                &state.project,
                viewport.start,
                viewport.length,
                self.timeline_nav
                    .snap_grid
                    .with_platform_modifier(secondary),
                x,
                timeline,
            )?;
            state.project.tempo_map().frame_to_beat(frame).ok()?
        };
        Some(LibraryTarget {
            existing,
            before,
            line,
            beat,
        })
    }

    pub(in crate::editor) fn hover_library_item(
        &self,
        drag: &LibraryDrag,
        point: Point<Pixels>,
        secondary: bool,
        cx: &mut Context<Self>,
    ) {
        let target = self.library_target(drag, point, secondary);
        drag.line.set(target.and_then(|t| t.line));
        if drag.hover.target.replace(target) != target {
            cx.notify();
        }
    }

    pub(in crate::editor) fn drop_library_item(
        &mut self,
        drag: &LibraryDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        drag.line.set(None);
        drag.hover.target.set(None);
        self.browser.saved_clip = None;
        cx.notify();
        let Some(LibraryTarget {
            existing,
            before,
            beat,
            ..
        }) = self.library_target(
            drag,
            window.mouse_position(),
            window.modifiers().secondary(),
        )
        else {
            return;
        };
        let loaded = drag.hover.loaded.take().map(|(source, _)| source);
        let (generation, revision, path) = (drag.generation, drag.revision, drag.path.clone());
        self.stop_browser_preview_for_drop();
        self.focus.focus(window);
        cx.spawn(async move |this, cx| {
            let source = match loaded {
                Some(source) => Ok(source),
                None => {
                    cx.background_executor()
                        .spawn(async move { read_library_item(path) })
                        .await
                }
            };
            let _ = this.update(cx, |view, cx| {
                match source {
                    Ok(source) => view.start_track_clipboard(
                        generation,
                        revision,
                        TrackClipboardAction::Import {
                            source: source.at_library_drop(existing, beat),
                            before,
                        },
                    ),
                    Err(error) => view.error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
