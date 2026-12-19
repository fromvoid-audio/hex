//! History, duplication, and clip-nudge editing helpers for `EditorView`.

use super::super::EditorView;
use super::super::device_automation::RangeEdit;
use gpui::{Context, Window};
use hex_project::Command;
use hex_session::service::Request as SessionRequest;

impl EditorView {
    pub(in crate::editor) fn history_action(
        &mut self,
        request: SessionRequest,
        cx: &mut Context<Self>,
    ) {
        if !self.cancel_clip_curve_drag()
            && !self.cancel_sampler_drafts(cx)
            && !self.cancel_gain_draft(cx)
            && super::super::device_panel::finalize_controls(self, cx)
        {
            self.cancel_duplicate_chain();
            self.cancel_queued_section();
            self.enqueue_device_barrier(request);
        }
        cx.notify();
    }

    pub(super) fn duplicate_key(
        &mut self,
        kind: super::super::duplicate::DuplicateKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if kind == super::super::duplicate::DuplicateKind::Independent
            && self.recording.computer_keyboard.accepts_key("d")
        {
            return;
        }
        if window
            .context_stack()
            .iter()
            .any(|context| context.contains("hex_text_editing"))
        {
            return;
        }
        if self.edit_automation_range(RangeEdit::Duplicate, window, cx) {
            return;
        }
        if self.track_clipboard_shortcut(
            window,
            super::super::track_clipboard::Shortcut::Duplicate {
                without_clips: false,
            },
        ) {
            cx.notify();
            return;
        }
        if self.duplicate_section(window) {
            cx.notify();
            return;
        }
        if self.midi_editor.focus.is_focused(window) {
            if !self.duplicate_midi_time_selection() {
                self.duplicate_piano_notes();
            }
            cx.notify();
            return;
        }
        if self.duplicate_time_selection(window) {
            cx.notify();
            return;
        }
        if !self.focus.is_focused(window) && !self.midi_editor.focus.is_focused(window) {
            return;
        }
        if self.mode == super::super::EditorMode::Session
            && !self.midi_editor.focus.is_focused(window)
            && self.session_grid.selected_cell.is_none()
            && self.session_grid.selected_scene.is_some()
        {
            self.duplicate_selected_scene();
        } else if kind == super::super::duplicate::DuplicateKind::Independent {
            self.duplicate_selected();
        } else {
            self.duplicate_selected_with_kind(kind);
        }
        cx.notify();
    }

    pub(in crate::editor) fn step_frames(&self) -> u64 {
        self.state
            .as_ref()
            .map_or(12_000, |state| u64::from(state.project.sample_rate()) / 4)
    }

    pub(in crate::editor) fn nudge_grid_context(
        &self,
        platform: bool,
    ) -> Option<(
        super::super::musical_time::SnapGrid,
        super::super::viewport::Viewport,
        f32,
    )> {
        let grid = self.timeline_nav.snap_grid.with_platform_modifier(platform);
        let state = self.state.as_ref()?;
        let viewport = self.visible_viewport(state.timeline_frames);
        if grid.is_off() {
            return Some((grid, viewport, 1.0));
        }
        let bounds = self.timeline_caches.arrangement_bounds.filter(|_| {
            self.timeline_caches.arrangement_bounds_epoch
                == self.timeline_caches.drag_layout_generation
        })?;
        let width = bounds.width - self.track_header_width();
        (width.is_finite() && width > 0.0).then_some((grid, viewport, width))
    }

    pub(in crate::editor) fn nudge_audio_clip(
        &mut self,
        clip: hex_project::ClipId,
        right: bool,
        platform: bool,
    ) {
        if self.edit_pending() {
            return;
        }
        let Some((grid, viewport, width)) = self.nudge_grid_context(platform) else {
            return;
        };
        if grid.is_off() {
            let step = self.step_frames() as i64;
            self.enqueue(SessionRequest::Edit(Command::from(
                hex_project::ClipCommand::NudgeClip {
                    clip,
                    frames: if right { step } else { -step },
                },
            )));
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(item) = state.project.clip(clip) else {
            return;
        };
        let Some(start) = grid.adjacent_frame(&state.project, item.start(), viewport, width, right)
        else {
            return;
        };
        if start.checked_add(item.duration()).is_none() {
            self.error = Some("clip nudge exceeds the timeline range".into());
            return;
        }
        let Some(track) = state
            .project
            .tracks()
            .iter()
            .find(|track| track.clips().iter().any(|item| item.id() == clip))
            .map(|track| track.id())
        else {
            return;
        };
        self.enqueue(SessionRequest::Edit(Command::from(
            hex_project::ClipCommand::MoveClip { clip, track, start },
        )));
    }
}
