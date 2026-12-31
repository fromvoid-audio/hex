//! Rectangular and additive Console selections. The focused cell must
//! belong to the selection, including after an additive removal.
use super::*;
use hex_project::{ClipCommand, Project};
use std::collections::BTreeSet;
type Cell = (TrackId, SceneId);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::editor) struct CellBlock {
    pub(in crate::editor) only: Option<BTreeSet<Cell>>,
    /// Cell the block grows from. The selected cell is the opposite corner.
    anchor: (TrackId, SceneId),
    corner: (TrackId, SceneId),
    pub(in crate::editor) tracks: Vec<TrackId>,
    pub(in crate::editor) scenes: Vec<SceneId>,
}

impl CellBlock {
    pub(in crate::editor) fn contains(&self, track: TrackId, scene: SceneId) -> bool {
        self.only.as_ref().map_or_else(
            || self.tracks.contains(&track) && self.scenes.contains(&scene),
            |only| only.contains(&(track, scene)),
        )
    }

    pub(in crate::editor) fn clips(&self, project: &Project) -> Vec<ClipId> {
        let cells = project.session_cells().iter();
        cells
            .filter(|cell| self.contains(cell.track(), cell.scene()))
            .filter_map(|cell| match cell.content() {
                SessionCellContent::Midi(clip) => Some(clip.id()),
                SessionCellContent::Audio(clip) => Some(clip.id()),
                SessionCellContent::Stop => None,
            })
            .collect()
    }
}

/// The items from `a` to `b`, in either direction.
fn between<T: Copy + PartialEq>(items: &[T], a: T, b: T) -> Option<Vec<T>> {
    let position = |item| items.iter().position(|other| *other == item);
    let (a, b) = (position(a)?, position(b)?);
    Some(items[a.min(b)..=a.max(b)].to_vec())
}

impl EditorView {
    fn cell_block_between(
        &self,
        anchor: (TrackId, SceneId),
        corner: (TrackId, SceneId),
    ) -> Option<CellBlock> {
        let project = &self.state.as_ref()?.project;
        let projection = &self.timeline_nav.arrangement_focus.projection;
        // Drum pads have no cells of their own.
        let tracks: Vec<_> = projection
            .console_indices
            .iter()
            .filter_map(|index| project.tracks().get(*index))
            .filter(|track| !track.is_drum_pad())
            .map(|track| track.id())
            .collect();
        let scenes: Vec<_> = project.scenes().iter().map(|scene| scene.id()).collect();
        Some(CellBlock {
            only: None,
            anchor,
            corner,
            tracks: between(&tracks, anchor.0, corner.0)?,
            scenes: between(&scenes, anchor.1, corner.1)?,
        })
    }

    /// The selected block, following track and scene moves since it was made.
    pub(in crate::editor) fn selected_cell_block(&self) -> Option<CellBlock> {
        if let Some(press) = self.session_grid.cell_marquee
            && let Some(corner) = press.corner
        {
            return self.cell_block_between(press.anchor, corner);
        }
        let block = self.session_grid.cell_block.as_ref()?;
        if self.session_grid.selected_cell != Some(block.corner) {
            return None;
        }
        if block.only.is_some() {
            let project = &self.state.as_ref()?.project;
            return (block.tracks.iter().all(|t| project.track(*t).is_some())
                && block
                    .scenes
                    .iter()
                    .all(|s| project.scenes().iter().any(|scene| scene.id() == *s)))
            .then(|| block.clone());
        }
        self.cell_block_between(block.anchor, block.corner)
    }

    /// Shift-click: select every cell from the anchor to this one.
    pub(super) fn extend_cell_block(
        &mut self,
        track: TrackId,
        scene: SceneId,
        event: &gpui::ClickEvent,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.modifiers().secondary() && !event.modifiers().shift {
            if self.focus_clip_details(window, cx) {
                self.focus.focus(window);
                self.advance_selection_intent();
                self.toggle_console_cell((track, scene));
            }
            return true;
        }
        if !event.modifiers().shift {
            return false;
        }
        let Some(anchor) = self
            .selected_cell_block()
            .map(|block| block.anchor)
            .or(self.session_grid.selected_cell)
        else {
            return false;
        };
        if self.cell_block_between(anchor, (track, scene)).is_none() {
            return false;
        }
        if self.focus_clip_details(window, cx) {
            self.focus.focus(window);
            self.advance_selection_intent();
            self.select_cell_block(anchor, (track, scene));
        }
        true
    }

    fn toggle_console_cell(&mut self, cell: Cell) {
        let block = self.selected_cell_block();
        let mut selected: BTreeSet<_> = match block {
            Some(block) => block.only.unwrap_or_else(|| {
                block
                    .tracks
                    .iter()
                    .flat_map(|&t| block.scenes.iter().map(move |&s| (t, s)))
                    .collect()
            }),
            None => self.session_grid.selected_cell.into_iter().collect(),
        };
        let corner = if selected.remove(&cell) {
            let Some(&next) = selected.last() else {
                self.session_grid.selected_cell = None;
                self.session_grid.cell_block = None;
                self.selected_clip = None;
                return;
            };
            next
        } else {
            selected.insert(cell);
            cell
        };
        self.select_sparse_cells(selected, corner);
    }

    pub(in crate::editor) fn select_sparse_cells(
        &mut self,
        selected: BTreeSet<Cell>,
        corner: Cell,
    ) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let tracks: Vec<_> = state
            .project
            .tracks()
            .iter()
            .map(|t| t.id())
            .filter(|t| selected.iter().any(|c| c.0 == *t))
            .collect();
        let rows = state.project.scenes();
        let mut indices = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| selected.iter().any(|c| c.1 == r.id()))
            .map(|(i, _)| i);
        let Some(first) = indices.next() else {
            return;
        };
        let last = indices.next_back().unwrap_or(first);
        let scenes = rows[first..=last].iter().map(|s| s.id()).collect();
        self.select_cell_block(corner, corner);
        if selected.len() > 1 {
            self.session_grid.cell_block = Some(CellBlock {
                anchor: corner,
                corner,
                tracks,
                scenes,
                only: Some(selected),
            });
        }
    }

    fn select_cell_block(&mut self, anchor: (TrackId, SceneId), corner: (TrackId, SceneId)) {
        let clip = self.state.as_ref().and_then(|state| {
            match state.project.session_cell(corner.0, corner.1) {
                Some(SessionCellContent::Midi(clip)) => Some(clip.id()),
                _ => None,
            }
        });
        match clip {
            Some(clip) => self.select_session_midi(corner.0, corner.1, clip),
            None => self.select_session_cell(corner.0, corner.1),
        }
        self.session_grid.cell_block = (anchor != corner)
            .then(|| self.cell_block_between(anchor, corner))
            .flatten();
    }

    /// Select the copy of `source` whose first row is `scene`.
    pub(in crate::editor) fn select_copied_block(
        &mut self,
        source: &CellBlock,
        scene: SceneId,
    ) -> bool {
        let last = self.state.as_ref().and_then(|state| {
            let mut rows = state.project.scenes().iter().map(|scene| scene.id());
            rows.find(|row| *row == scene)?;
            match source.scenes.len() {
                1 => Some(scene),
                count => rows.nth(count - 2),
            }
        });
        let (Some(last), Some(&left), Some(&right)) =
            (last, source.tracks.first(), source.tracks.last())
        else {
            return false;
        };
        if let Some(only) = &source.only {
            let Some(state) = self.state.as_ref() else {
                return false;
            };
            let targets = state
                .project
                .scenes()
                .iter()
                .map(|s| s.id())
                .skip_while(|s| *s != scene);
            let rows: std::collections::BTreeMap<_, _> =
                source.scenes.iter().copied().zip(targets).collect();
            let mapped = only
                .iter()
                .map(|&(track, row)| (track, rows[&row]))
                .collect();
            self.select_sparse_cells(mapped, (source.corner.0, rows[&source.corner.1]));
        } else {
            self.select_cell_block((left, scene), (right, last));
        }
        true
    }

    /// Delete the selected block. A single cell keeps its own path.
    pub(in crate::editor) fn delete_cell_block(&mut self, window: &gpui::Window) -> bool {
        if self.mode != EditorMode::Session || self.midi_editor.focus.is_focused(window) {
            return false;
        }
        let Some(block) = self.selected_cell_block() else {
            return false;
        };
        if self.enqueue(Request::Edit(Command::from(
            ClipCommand::ClearSessionCells {
                only: block.only,
                tracks: block.tracks,
                scenes: block.scenes,
            },
        ))) {
            self.cancel_duplicate_chain();
            self.cancel_midi_note_gesture();
            self.selected_clip = None;
            self.session_grid.cell_block = None;
        }
        true
    }
}

#[derive(Clone, Copy)]
pub(in crate::editor) struct CellMarquee {
    anchor: Cell,
    corner: Option<Cell>,
    start: gpui::Point<gpui::Pixels>,
    revision: u64,
    generation: u64,
}

impl EditorView {
    pub(super) fn marquee_cell(
        cell: gpui::Stateful<Div>,
        target: Cell,
        empty: bool,
        revision: u64,
        generation: u64,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let entity = cx.entity();
        cell.on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |view, event: &gpui::MouseDownEvent, _, _| {
                view.session_grid.cell_marquee =
                    (empty || event.modifiers.secondary()).then_some(CellMarquee {
                        anchor: target,
                        corner: None,
                        start: event.position,
                        revision,
                        generation,
                    });
            }),
        )
        .child(
            gpui::canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let visible = bounds.intersect(&window.content_mask().bounds);
                    // Capture before the ordinary clip drag starts. Use painted bounds
                    // so clipped columns and the scrolled scene list stay aligned.
                    window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                        if !phase.capture()
                            || event.pressed_button != Some(gpui::MouseButton::Left)
                            || !visible.contains(&event.position)
                        {
                            return;
                        }
                        let Some(press) = entity.read(cx).session_grid.cell_marquee else {
                            return;
                        };
                        if (press.start - event.position).magnitude() < 3.0
                            && press.corner.is_none()
                        {
                            return;
                        }
                        cx.stop_propagation();
                        if press.corner != Some(target) {
                            entity.update(cx, |v, cx| {
                                if v.session_callback_current(press.revision, press.generation) {
                                    v.session_grid.cell_marquee = Some(CellMarquee {
                                        corner: Some(target),
                                        ..press
                                    });
                                    cx.notify();
                                }
                            });
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
    }
    pub(super) fn finish_cell_marquee(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let Some(press) = self.session_grid.cell_marquee.take() else {
            return;
        };
        let Some(corner) = press.corner else {
            return;
        };
        if self.session_callback_current(press.revision, press.generation)
            && self.focus_clip_details(window, cx)
        {
            self.focus.focus(window);
            self.advance_selection_intent();
            self.select_cell_block(press.anchor, corner);
        }
        cx.notify();
    }
}
