//! Time-selection copy, cut, paste, insert, and delete worker commands.

use super::*;
use crate::editor::EditorMode;
use gpui::{Context, Window};
use hex_project::Command;
use hex_session::service::{ExportControl, Request};
use std::sync::atomic::Ordering;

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
        if self.scene_time_range().is_some() {
            self.error = Some(self.range_without_tracks_reason().into());
            return;
        }
        let Some(range) = self.content_time_selection() else {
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
            .set_automation_locked(self.tracks.automation_view.locked);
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

    /// Directly selected clips keep their own boundaries. Explicit time
    /// and section selections still fill one continuous range.
    pub(in super::super) fn paste_over_selection(&mut self, window: &Window, cx: &Context<Self>) {
        if !self.focus.is_focused(window)
            || !self.paste_shortcut_allowed(window, cx, false)
            || !self.can_convert_arrangement_selection()
        {
            return;
        }
        let range = self.content_time_selection();
        if range.is_none()
            && self.selected_clip_count() > 1
            && matches!(self.section_loop_bounds(), Ok(None))
        {
            self.enqueue_arrangement_paste(Request::PasteOverClips(self.selected_clip_ids()));
            return;
        }
        let range = range.or_else(|| {
            self.convert_arrangement_selection_to_time();
            self.content_time_selection()
        });
        if let Some(range) = range {
            self.enqueue_arrangement_paste(Request::PasteTimeRangeInto(range));
        }
    }

    pub(in super::super) fn insert_time_selection(&mut self, window: &Window) {
        self.paste_or_insert_time_selection(true, window);
    }

    fn paste_shortcut_allowed(
        &self,
        window: &Window,
        cx: &Context<Self>,
        browser_sample: bool,
    ) -> bool {
        if self.recording.computer_keyboard.enabled
            || self.tracks.automation_view.enabled
            || self.tracks.name.is_editing()
            || self.interaction.clip_name_edit.is_some()
            || self.timeline_nav.sections.naming()
            || self.project_tempo_editing(cx)
            || self.gain_numeric_editing(cx)
            || self.clip_numeric_editing(cx)
            || self.has_blocking_overlay()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.device_panel.preset_dialog_open
            || window
                .context_stack()
                .iter()
                .any(|c| c.contains("hex_text_editing") || c.contains("hex_text_input"))
        {
            return false;
        }
        !(self.midi_editor.focus.is_focused(window)
            || self.audio_detail.focus.is_focused(window)
            || !(self.focus.is_focused(window)
                || self.track_header_focused(window)
                || browser_sample))
    }

    fn selection_blocks_playhead_paste(&self) -> bool {
        let Some(press) = &self.interaction.time_selection_gesture else {
            return false;
        };
        press.moved
            || press.mute_brush
            || press.tail_press.is_some()
            || press.locator_strip_press
            || self.interaction.time_selection_project_scope
            || self.browser.marked_sample.is_some()
            || press.selection.anchor_track != self.selected_track
            || press.generation != self.project_generation
            || self
                .state
                .as_ref()
                .is_none_or(|state| state.revision != press.revision)
    }

    /// A live V tap follows the beat leaving Main, including across loop wraps.
    /// Stopped pastes still target the edit cursor, even after a pause.
    pub(in crate::editor) fn live_paste_position(&self) -> u64 {
        if self
            .audio_status()
            .is_some_and(|status| status.playing.load(Ordering::Acquire))
        {
            self.audible_cursor_position()
        } else {
            self.cursor_position()
        }
    }

    pub(in super::super) fn paste_in_place(&mut self, window: &Window, cx: &Context<Self>) -> bool {
        if !self.paste_shortcut_allowed(window, cx, self.marked_browser_sample_focused(window)) {
            return false;
        }
        if self.mode != EditorMode::Arrangement {
            self.error = Some("paste in place refused · select an arrangement track".into());
            return true;
        }
        if self.track_resize_active()
            || self.track_reorder_active()
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.selection_blocks_playhead_paste()
            || self.interaction.time_range_move_gesture.is_some()
            || self.recording.audio.pending_commit_path.is_some()
        {
            self.error = Some("paste in place refused · arrangement is busy".into());
            return true;
        }
        if self.place_marked_sample(cx) {
            return true;
        }
        let Some(state) = self.state.as_ref() else {
            self.error = Some("paste in place refused · no project".into());
            return true;
        };
        let Some(track) = self
            .selected_track
            .filter(|id| state.project.track(*id).is_some())
        else {
            self.error = Some("paste in place refused · select an arrangement track".into());
            return true;
        };
        let status = self.audio_status();
        let transport_epoch = status.map(|status| status.transport_epoch.load(Ordering::Acquire));
        let cursor = self.live_paste_position();
        let grid = match self.resolve_input_grid() {
            Ok(grid) => grid,
            Err(error) => {
                self.error = Some(error.into());
                return true;
            }
        };
        let frame = match grid.snap_frame(state.project.tempo_map(), cursor) {
            Ok(frame) => frame,
            Err(_) => {
                self.error = Some("paste in place refused · cannot resolve input grid".into());
                return true;
            }
        };
        let audition_timing = status.zip(transport_epoch).and_then(|(status, epoch)| {
            let output_identity = self.audio.as_ref()?.control.output_identity()?;
            (self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
                && status.playing.load(Ordering::Acquire)
                && status.transport_epoch.load(Ordering::Acquire) == epoch)
                .then_some(hex_engine::playback::BrowserAuditionTiming {
                    live_paste: None,
                    grid,
                    output_identity,
                    transport_epoch: epoch,
                })
        });
        // A lane press already selected the track. End that point gesture
        // before submission so release cannot turn it into a range edit.
        self.finish_time_selection_gesture();
        self.error = None;
        self.enqueue_arrangement_paste(Request::PasteInPlace {
            track,
            frame,
            audition_timing,
        });
        true
    }

    pub(in super::super) fn paste_bounce(&mut self, window: &Window, cx: &Context<Self>) -> bool {
        if !self.paste_shortcut_allowed(window, cx, false) {
            return false;
        }
        if self.mode != EditorMode::Arrangement {
            self.error = Some("paste bounce refused · select an arrangement track".into());
            return true;
        }
        if let Some(error) = self.active_bounce_busy_error() {
            self.error = Some(error.into());
            return true;
        }
        if self.edit_pending()
            || self.track_resize_active()
            || self.track_reorder_active()
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.time_range_move_gesture.is_some()
            || self.recording.audio.pending_commit_path.is_some()
        {
            self.error = Some("finish or cancel the current edit before bouncing".into());
            return true;
        }
        let Some(state) = self.state.as_ref() else {
            self.error = Some("paste bounce refused · no project".into());
            return true;
        };
        let (track, frame) = if let Some((track, frame)) = self.time_selection_paste_target() {
            (track, frame)
        } else {
            let Some(track) = self
                .selected_track
                .filter(|id| state.project.track(*id).is_some())
            else {
                self.error = Some("paste bounce refused · select an arrangement track".into());
                return true;
            };
            let grid = match self.resolve_input_grid() {
                Ok(grid) => grid,
                Err(error) => {
                    self.error = Some(error.into());
                    return true;
                }
            };
            let frame = match grid.snap_frame(state.project.tempo_map(), self.cursor_position()) {
                Ok(frame) => frame,
                Err(_) => {
                    self.error = Some("paste bounce refused · cannot resolve input grid".into());
                    return true;
                }
            };
            (track, frame)
        };
        let Some(owner) = state.project.track(track) else {
            self.error = Some("paste bounce refused · select an arrangement track".into());
            return true;
        };
        if owner.is_group() {
            self.error = Some("paste bounce requires an ordinary track".into());
            return true;
        }
        let revision = state.revision;
        let lock = super::super::bounce_lock::BounceLock::for_paste_target(
            self.project_generation,
            &state.project,
            track,
        );
        let control = ExportControl::default();
        self.error = None;
        if self.enqueue(Request::PasteBounce {
            project_generation: self.project_generation,
            revision,
            track,
            frame,
            control: control.clone(),
        }) {
            self.persistence.bounce_fraction = 0.0;
            self.persistence.bounce_progress_revision = 0;
            self.persistence.in_place_bounce = None;
            self.persistence.bounce_target = None;
            self.persistence.bounce_lock = Some(lock);
            self.persistence.bounce_control = Some(control);
            self.status = "bouncing pasted audio".into();
        }
        true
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
        } else if let Some(range) = self.content_time_selection() {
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
        self.enqueue_arrangement_paste(request);
    }

    fn enqueue_arrangement_paste(&mut self, request: Request) {
        self.service
            .set_automation_locked(self.tracks.automation_view.locked);
        // A clip-clipboard paste selects its acknowledged births.
        let intent = super::super::group_copy::Pending::capture_paste(self, &request);
        let ordinary = matches!(
            request,
            Request::PasteTimeRange { .. }
                | Request::PasteTimeRangeInto(_)
                | Request::PasteOverClips(_)
        );
        let before_pending = self.worker_requests_pending;
        if !self.enqueue(request) {
            return;
        }
        if ordinary {
            // Acknowledge admission immediately. Only committed views may paint clips.
            self.status = "pasting".into();
        }
        if let Some(mut intent) = intent {
            if self.worker_requests_pending > before_pending {
                intent.submitted(self.worker_requests_pending);
            }
            self.pending_edits.pending_group_copy = Some(intent);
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
        if self.scene_time_range().is_some() {
            self.error = Some(self.range_without_tracks_reason().into());
            return true;
        }
        let Some(range) = self.content_time_selection() else {
            return false;
        };
        if self.enqueue(Request::Edit(
            Command::from(hex_project::ClipCommand::DeleteTimeRange { range })
                .with_locked_automation(self.tracks.automation_view.locked),
        )) {
            self.cancel_duplicate_chain();
            self.selected_clip = None;
        }
        true
    }
}
