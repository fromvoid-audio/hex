//! Option-F fits fades to the focused range, falling back to default edge
//! fades on selected clips or the selected audio event. Command-Option-F only acts on a range.
//! Project commands own fade fitting, source handles and atomic history.
use super::{EditorMode, EditorView};
use gpui::{Context, Window};
use hex_project::Command;
use hex_session::service::Request;

impl EditorView {
    pub(super) fn apply_clip_fades(&mut self, window: &Window, cx: &Context<Self>) {
        if self.create_selection_fades(window, cx) {
            return;
        }
        if self.audio_detail.focus.is_focused(window) {
            if self.mode == EditorMode::Arrangement
                && self.arrangement_view_change_available(cx)
                && !self.device_panel.has_pending_draft(cx)
            {
                self.fade_selected_event();
            }
            return;
        }
        if self.mode != EditorMode::Arrangement
            || self.tracks.automation_view.enabled
            || !(self.focus.is_focused(window) || self.track_header_focused(window))
        {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let clips: Vec<_> = self
            .selected_clip_ids()
            .into_iter()
            .filter(|&id| state.project.clip(id).is_some())
            .collect();
        if clips.is_empty() {
            return;
        }
        if self.arrangement_view_change_available(cx) && !self.device_panel.has_pending_draft(cx) {
            self.cancel_duplicate_chain();
            self.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::FadeUnfadedClips {
                    clips,
                    milliseconds: self.settings.track_defaults.split_fade_ms(),
                },
            )));
        }
    }

    /// A focused range owns the shortcut even when its edit is blocked or stale.
    pub(super) fn create_selection_fades(&mut self, window: &Window, cx: &Context<Self>) -> bool {
        if self.mode != EditorMode::Arrangement {
            return false;
        }
        let events_focused = self.audio_detail.focus.is_focused(window);
        let arranger_focused = self.focus.is_focused(window) || self.track_header_focused(window);
        if events_focused {
            let Some((start, end)) = self.audio_loop_time_selection().filter(|(a, b)| a < b) else {
                return false;
            };
            if !self.arrangement_view_change_available(cx)
                || self.device_panel.has_pending_draft(cx)
                || self.audio_detail.event.gesture.is_some()
            {
                return true;
            }
            let Some(clip) = self.detail_clip_id() else {
                return true;
            };
            self.cancel_duplicate_chain();
            self.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::CreateAudioEventFades { clip, start, end },
            )));
            return true;
        }
        if !arranger_focused
            || self.tracks.automation_view.enabled
            || self
                .interaction
                .time_selection
                .is_none_or(|s| s.anchor_frame == s.end_frame)
        {
            return false;
        }
        if !self.arrangement_view_change_available(cx) || self.device_panel.has_pending_draft(cx) {
            return true;
        }
        let Some(range) = self.normalized_time_selection() else {
            self.error = Some("fade time selection is no longer available".into());
            return true;
        };
        self.cancel_duplicate_chain();
        self.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::CreateArrangementFades { range },
        )));
        true
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "selection_fades_ui_tests.rs"]
mod tests;
