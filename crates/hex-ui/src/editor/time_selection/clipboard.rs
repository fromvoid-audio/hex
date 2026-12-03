//! Time-selection copy, cut, paste, insert, and delete worker commands.

use super::*;

impl EditorView {
    pub(in super::super) fn copy_time_selection(&mut self, cut: bool, window: &Window) {
        if self.track_clipboard_shortcut(
            window,
            if cut {
                super::super::track_clipboard::Shortcut::Cut
            } else {
                super::super::track_clipboard::Shortcut::Copy
            },
        ) {
            return;
        }
        if self.mode != EditorMode::Arrangement
            || self.midi_editor.focus.is_focused(window)
            || !self.focus.is_focused(window)
        {
            return;
        }
        let Some(range) = self.normalized_time_selection() else {
            let clips = self.selected_clip_ids();
            if !clips.is_empty() {
                if cut {
                    if self.enqueue(Request::CutClips(clips)) {
                        self.cancel_duplicate_chain();
                        self.cancel_midi_note_gesture();
                    }
                } else {
                    self.enqueue(Request::CopyClips(clips));
                }
            }
            return;
        };
        self.service
            .set_automation_locked(self.automation_view.locked);
        self.enqueue(if cut {
            Request::CutTimeRange(range)
        } else {
            Request::CopyTimeRange(range)
        });
    }

    pub(in super::super) fn paste_time_selection(&mut self, window: &Window) {
        if self.track_clipboard_shortcut(window, super::super::track_clipboard::Shortcut::Paste) {
            return;
        }
        self.paste_or_insert_time_selection(false, window);
    }

    pub(in super::super) fn insert_time_selection(&mut self, window: &Window) {
        self.paste_or_insert_time_selection(true, window);
    }

    fn paste_or_insert_time_selection(&mut self, insert: bool, window: &Window) {
        if self.mode != EditorMode::Arrangement
            || self.midi_editor.focus.is_focused(window)
            || !self.focus.is_focused(window)
        {
            return;
        }
        let request = if insert {
            let Some((track, frame)) = self.time_selection_paste_target() else {
                return;
            };
            Request::InsertTimeRange { track, frame }
        } else if let Some(range) = self.normalized_time_selection() {
            Request::PasteTimeRangeInto(range)
        } else if let Some((track, frame)) = self
            .interaction
            .edit_cursor
            .and_then(|cursor| Some((cursor.track?, cursor.frame)))
        {
            Request::PasteTimeRange { track, frame }
        } else {
            return;
        };
        self.service
            .set_automation_locked(self.automation_view.locked);
        // A clip-clipboard paste selects its acknowledged births.
        let intent = super::super::group_copy::Pending::capture_paste(self, &request);
        let before_pending = self.worker_requests_pending;
        if self.enqueue(request)
            && let Some(mut intent) = intent
        {
            if self.worker_requests_pending > before_pending {
                intent.submitted(self.worker_requests_pending);
            }
            self.pending_group_copy = Some(intent);
        }
    }

    pub(in super::super) fn time_selection_paste_target(&self) -> Option<(TrackId, u64)> {
        self.normalized_time_selection()
            .and_then(|range| {
                range
                    .tracks()
                    .first()
                    .copied()
                    .map(|track| (track, range.start()))
            })
            .or_else(|| {
                self.interaction
                    .edit_cursor
                    .and_then(|cursor| Some((cursor.track?, cursor.frame)))
            })
    }

    pub(in super::super) fn delete_time_selection(&mut self, window: &Window) -> bool {
        if self.mode != EditorMode::Arrangement
            || self.midi_editor.focus.is_focused(window)
            || !self.focus.is_focused(window)
        {
            return false;
        }
        let Some(range) = self.normalized_time_selection() else {
            return false;
        };
        if self.enqueue(Request::Edit(
            Command::DeleteTimeRange { range }.with_locked_automation(self.automation_view.locked),
        )) {
            self.cancel_duplicate_chain();
            self.selected_clip = None;
        }
        true
    }
}
