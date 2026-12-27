//! View-only selection changes on the worker's bounded history. A new
//! selection intent relinquishes ownership, even at the same coordinates.

use super::{EditorView, TimeSelection, TrackId};
use crate::editor::edit_cursor::EditCursor;
use hex_session::service::Event;

#[derive(Clone, Copy)]
pub(in crate::editor) struct DuplicateSelection {
    range: TimeSelection,
    project_scope: bool,
    cursor: Option<EditCursor>,
    track: Option<TrackId>,
}

pub(in crate::editor) struct TimeDuplicate {
    depth: usize,
    source: DuplicateSelection,
    copy: DuplicateSelection,
}

impl EditorView {
    pub(in crate::editor) fn duplicate_selection_snapshot(&self) -> Option<DuplicateSelection> {
        Some(DuplicateSelection {
            range: self.interaction.time_selection?,
            project_scope: self.interaction.time_selection_project_scope,
            cursor: self.interaction.edit_cursor,
            track: self.selected_track,
        })
    }

    /// Only the two successful duplicate receipts that advance the range
    /// attach a selection to an edit. Pointer moves have their own intent.
    pub(in crate::editor) fn remember_time_duplicate(
        &mut self,
        event: &Event,
        source: Option<DuplicateSelection>,
    ) {
        let (Some(source), Some(copy), Some(history)) = (
            source,
            self.duplicate_selection_snapshot(),
            event.history_summary.as_ref(),
        ) else {
            return;
        };
        let depth = history.undo.len();
        if depth != 0 && source.range != copy.range {
            // At capacity, a run of identical duplicates can leave every
            // description unchanged. The receipt still proves a new edit.
            if history == &self.history_summary {
                self.advance_duplicate_history(depth);
            }
            self.interaction.time_duplicates.push(TimeDuplicate {
                depth,
                source,
                copy,
            });
        }
    }

    fn advance_duplicate_history(&mut self, depth: usize) {
        // A new edit discards the redo branch. The oldest entry also
        // expires when the bounded undo stack cannot grow any further.
        let previous = self.history_summary.undo.len();
        let expired = (previous + 1).saturating_sub(depth);
        self.interaction.time_duplicates.retain_mut(|entry| {
            if entry.depth > previous || entry.depth <= expired {
                return false;
            }
            entry.depth -= expired;
            true
        });
    }

    /// Run before observing new duplicate receipts and replacing the previous
    /// history summary. The worker reports committed history transitions only.
    pub(in crate::editor) fn reconcile_time_duplicate_history(&mut self, event: &Event) {
        let duplicates = &mut self.interaction.time_duplicates;
        if event.project_replaced {
            duplicates.clear();
            return;
        }
        if duplicates.is_empty() {
            return;
        }
        let Some(next) = &event.history_summary else {
            return;
        };
        let previous = self.history_summary.undo.len();
        let current = next.undo.len();
        if event.history_feedback.is_none() {
            if next.redo.is_empty() && next != &self.history_summary {
                self.advance_duplicate_history(current);
            }
            return;
        }
        let depth = previous.max(current);
        if previous.abs_diff(current) != 1 {
            duplicates.clear();
            return;
        }
        let Some(entry) = duplicates.iter().find(|entry| entry.depth == depth) else {
            return;
        };
        let (from, to) = if previous > current {
            (entry.copy, entry.source)
        } else {
            (entry.source, entry.copy)
        };
        if self.interaction.time_selection == Some(from.range)
            && self.interaction.time_selection_project_scope == from.project_scope
        {
            self.interaction.time_selection = Some(to.range);
            self.interaction.time_selection_project_scope = to.project_scope;
            self.interaction.edit_cursor = to.cursor;
            self.selected_track = to.track;
        }
    }
}
