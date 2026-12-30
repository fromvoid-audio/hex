//! One connected block of Console cells, selected and edited as a unit.
//!
//! The selected cell is one corner of the block, so moving the selection in
//! any other way retires the block.
use super::*;
use hex_project::{ClipCommand, Project};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::editor) struct CellBlock {
    /// Cell the block grows from. The selected cell is the opposite corner.
    anchor: (TrackId, SceneId),
    corner: (TrackId, SceneId),
    pub(in crate::editor) tracks: Vec<TrackId>,
    pub(in crate::editor) scenes: Vec<SceneId>,
}

impl CellBlock {
    pub(in crate::editor) fn contains(&self, track: TrackId, scene: SceneId) -> bool {
        self.tracks.contains(&track) && self.scenes.contains(&scene)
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
            anchor,
            corner,
            tracks: between(&tracks, anchor.0, corner.0)?,
            scenes: between(&scenes, anchor.1, corner.1)?,
        })
    }

    /// The selected block, following track and scene moves since it was made.
    pub(in crate::editor) fn selected_cell_block(&self) -> Option<CellBlock> {
        let block = self.session_grid.cell_block.as_ref()?;
        if self.session_grid.selected_cell != Some(block.corner) {
            return None;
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
        self.select_cell_block((left, scene), (right, last));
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
