//! Edit cursor placement, drop cursor installation, loop-enable retirement, and pulse tick lifecycle.

use super::{DropCursor, EditCursor, EditCursorTick, POINT_CLICK_SLOP_PX};
use crate::editor::{EditorMode, EditorView, time_selection::TimeSelection};
use gpui::{Context, Window};
use hex_project::{ClipId, TrackId};
use std::time::Instant;

impl EditorView {
    pub(super) fn cursor_is_current(&self, cursor: EditCursor) -> bool {
        self.state
            .as_ref()
            .is_some_and(|state| cursor.is_current(self.project_generation, &state.project))
    }

    pub(in crate::editor) fn project_point_cursor(&self) -> Option<EditCursor> {
        self.interaction
            .edit_cursor
            .filter(|cursor| cursor.track.is_none() && self.cursor_is_current(*cursor))
    }

    pub(in crate::editor) fn place_edit_cursor(
        &mut self,
        track: TrackId,
        pointer_x: f32,
        free: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.cursor_click_available() {
            return;
        }
        let Some(lane) = self.timeline_caches.drag_lanes.get(&track).copied() else {
            return;
        };
        if self
            .state
            .as_ref()
            .is_none_or(|state| state.project.track(track).is_none())
        {
            return;
        }
        let Some(frame) = self.cursor_frame_at(pointer_x, lane, free) else {
            return;
        };
        self.clear_automation_range();
        self.set_point_cursor(Some(track), frame);
        self.interaction.time_selection = Some(TimeSelection {
            anchor_track: Some(track),
            end_track: Some(track),
            anchor_frame: frame,
            end_frame: frame,
        });
        self.interaction.time_selection_project_scope = false;
        let under_pointer = self.arrangement_clip_at(track, frame, self.selected_clip);
        let selected_clip_under_pointer =
            under_pointer.is_some() && under_pointer == self.selected_clip;
        self.select_lane_track(track);
        self.interaction.edit_cursor_in_selected_clip =
            self.selected_clip.filter(|_| selected_clip_under_pointer);
        if under_pointer.is_none() {
            self.focus_track_details(window);
        } else if !selected_clip_under_pointer {
            // A cursor inside a clip keeps it in the clip editor (see detail_context).
            self.set_detail_context(under_pointer);
            self.focus_detail_context(window, cx);
        }
        self.focus.focus(window);
        cx.notify();
    }

    fn cursor_click_available(&mut self) -> bool {
        if std::mem::take(&mut self.interaction.suppress_cursor_click) {
            return false;
        }
        self.interaction.context_menu.is_none()
            && !self.is_mark_brush_mode()
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open
            && self.mode == EditorMode::Arrangement
    }

    pub(in crate::editor) fn cursor_frame_at(
        &self,
        pointer_x: f32,
        lane: crate::editor::drag::LaneBounds,
        free: bool,
    ) -> Option<u64> {
        let state = self.state.as_ref()?;
        let viewport = self.visible_viewport(state.timeline_frames);
        let frame =
            crate::editor::seek::pointer_to_frame(pointer_x, lane.left, lane.width, viewport)?;
        self.timeline_nav
            .snap_grid
            .with_platform_modifier(free)
            .snap_frame(&state.project, frame, viewport, lane.width)
    }

    fn set_point_cursor(&mut self, track: Option<TrackId>, frame: u64) {
        self.advance_selection_intent();
        self.interaction.edit_cursor = Some(EditCursor::new(track, frame, self.project_generation));
        self.interaction.loop_start_over_clip = None;
    }

    /// Make a locator the next stopped play start using ordinary point-cursor precedence.
    pub(in crate::editor) fn place_locator_play_start(&mut self, frame: u64) {
        self.set_point_cursor(None, frame);
        self.interaction.edit_cursor_in_selected_clip = None;
        self.interaction.time_selection = None;
        self.interaction.time_selection_project_scope = false;
    }

    /// Place the Arrangement edit cursor from an automation-mode lane click
    /// without clearing retained background clip or time selections.
    pub(in crate::editor) fn place_automation_edit_cursor(&mut self, frame: u64) {
        self.set_point_cursor(None, frame);
        self.interaction.edit_cursor_in_selected_clip = None;
    }

    /// A held or released drag only paints a point. Commit its placement in
    /// the same receive as the canonical destination, so refusal or Escape
    /// naturally restores the original cursor. A later choice or lock wins.
    pub(in crate::editor) fn install_drop_cursor(
        &mut self,
        cursor: DropCursor,
        moved_clip: Option<ClipId>,
    ) {
        if self.mode != EditorMode::Arrangement
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.project_generation != cursor.generation
            || self.interaction.selection_intent_epoch != Some(cursor.epoch)
            || self
                .state
                .as_ref()
                .is_none_or(|s| s.project.track(cursor.track).is_none())
        {
            return;
        }
        self.advance_selection_intent();
        if let Some(clip) = moved_clip
            && !self.clip_is_selected(clip)
        {
            self.select_arrangement_clip(cursor.track, clip);
        }
        self.interaction.edit_cursor = Some(EditCursor::new(
            Some(cursor.track),
            cursor.frame,
            cursor.generation,
        ));
        self.interaction.time_selection = Some(TimeSelection {
            anchor_track: Some(cursor.track),
            end_track: Some(cursor.track),
            anchor_frame: cursor.frame,
            end_frame: cursor.frame,
        });
        self.interaction.time_selection_project_scope = false;
        // The grabbed clip's point also supersedes whole-rectangle selection.
        self.interaction.edit_cursor_in_selected_clip = self.selected_clip;
        self.interaction.clip_drop_cursor_epoch = self.interaction.selection_intent_epoch;
        self.interaction.loop_start_over_clip = None;
    }

    pub(in crate::editor) fn place_empty_arrangement_cursor(
        &mut self,
        event: &gpui::MouseClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = event.down.position;
        let end = event.up.position;
        let Some(lane) = self.painted_arrangement_tail(f32::from(end.x), f32::from(end.y)) else {
            return;
        };
        let plain = |mut modifiers: gpui::Modifiers| {
            modifiers.platform = false;
            modifiers == gpui::Modifiers::default()
        };
        if event.down.click_count != 1
            || !plain(event.down.modifiers)
            || !plain(event.up.modifiers)
            || (end - start).magnitude() > POINT_CLICK_SLOP_PX
            || self
                .painted_arrangement_tail(f32::from(start.x), f32::from(start.y))
                .is_none()
            || !self.cursor_click_available()
            || self.interaction.time_selection_key_held
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.time_range_move_gesture.is_some()
            || self.interaction.arrangement_pan.is_some()
            || self.timeline_nav.sections.held()
            || self.interaction.loop_rail_gesture.is_some()
            || self.locked_play_start_drag_active()
            || self.scrub_active()
            || self.track_resize_active()
            || self.track_reorder_active()
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.interaction.clip_paint_gesture.is_some()
            || cx.has_active_drag()
            || crate::editor::device_panel::picker_is_open(self)
        {
            return;
        }
        let Some(frame) = self.cursor_frame_at(f32::from(end.x), lane, event.up.modifiers.platform)
        else {
            return;
        };
        self.clear_automation_range();
        self.set_point_cursor(None, frame);
        self.interaction.edit_cursor_in_selected_clip = None;
        self.interaction.time_selection = None;
        self.interaction.time_selection_project_scope = false;
        self.focus.focus(window);
        cx.notify();
    }

    /// An acknowledged loop enable hands the next Play start to the loop start
    /// by retiring a placed point cursor; a new click overrides it again. Ranges
    /// keep precedence, and disabling the loop never restores the cursor.
    pub(in crate::editor) fn retire_point_cursor_on_loop_enable(&mut self, loop_was_enabled: bool) {
        let loop_enabled = self
            .state
            .as_ref()
            .and_then(|state| state.project.loop_region())
            .is_some_and(|region| region.enabled());
        if loop_was_enabled
            || !loop_enabled
            || self.pending_selection_loop_has_newer_intent()
            || self.interaction.edit_cursor.is_none()
            || self.normalized_time_selection().is_some()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.time_range_move_gesture.is_some()
        {
            return;
        }
        self.interaction.loop_start_over_clip =
            self.interaction.edit_cursor_in_selected_clip.take();
        self.interaction.edit_cursor = None;
        self.interaction.time_selection = None;
        self.interaction.time_selection_project_scope = false;
        self.interaction.suppress_cursor_click = false;
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn tick_edit_cursor(
        &mut self,
        now: Instant,
        theme: impl crate::theme::ThemeSource,
    ) -> bool {
        let tick = self.tick_edit_cursor_detailed(now, theme);
        tick.structural_changed || tick.pulse_changed
    }

    pub(in crate::editor) fn tick_edit_cursor_detailed(
        &mut self,
        now: Instant,
        theme: impl crate::theme::ThemeSource,
    ) -> EditCursorTick {
        let active_theme = theme.active_theme();
        let mut structural_changed = false;
        if self
            .interaction
            .locked_play_start
            .is_some_and(|cursor| !self.cursor_is_current(cursor))
        {
            self.interaction.locked_play_start = None;
            structural_changed |= self.cancel_locked_play_start_drag();
        }
        if self
            .interaction
            .locked_play_start_drag
            .is_some_and(|drag| !self.locked_play_start_drag_valid(drag))
        {
            structural_changed |= self.cancel_locked_play_start_drag();
        }
        if self.has_blocking_overlay()
            || self.persistence.close_prompt_open
            || (self.mode != EditorMode::Arrangement
                && (self.interaction.time_selection_gesture.is_some()
                    || self.interaction.time_range_move_gesture.is_some()))
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
        {
            return EditCursorTick {
                structural_changed: self.cancel_time_selection_gesture() || structural_changed,
                pulse_changed: false,
            };
        }
        // The locked triangles can outlive the point cursor or coexist with
        // range endpoints. Update them together from one elapsed-time phase.
        let lock_pulse_changed = self.mode == EditorMode::Arrangement
            && !self.interaction.play_start_at_beginning
            && self
                .interaction
                .locked_play_start
                .as_mut()
                .is_some_and(|locked| locked.pulse_locked_marker(now, active_theme));
        if self.interaction.time_selection_project_scope
            && let Some(state) = &self.state
        {
            let tracks = state.project.tracks();
            let first = tracks.first().map(|track| track.id());
            if let Some(cursor) = self.interaction.edit_cursor.as_mut() {
                cursor.track = first;
            }
            if let Some(selection) = self.interaction.time_selection.as_mut() {
                selection.anchor_track = first;
                selection.end_track = tracks.last().map(|track| track.id());
            }
        }
        let Some(cursor) = &mut self.interaction.edit_cursor else {
            return EditCursorTick {
                structural_changed: self.cancel_time_selection_gesture() || structural_changed,
                pulse_changed: lock_pulse_changed,
            };
        };
        if self
            .state
            .as_ref()
            .is_none_or(|state| !cursor.is_current(self.project_generation, &state.project))
        {
            self.interaction.edit_cursor = None;
            self.interaction.time_selection = None;
            self.interaction.time_selection_project_scope = false;
            self.interaction.time_selection_gesture = None;
            self.interaction.suppress_cursor_click = false;
            return EditCursorTick {
                structural_changed: true,
                pulse_changed: lock_pulse_changed,
            };
        }
        if !self.interaction.time_selection_project_scope
            && self.interaction.time_selection.is_some_and(|selection| {
                self.state.as_ref().is_none_or(|state| {
                    [selection.anchor_track, selection.end_track]
                        .into_iter()
                        .any(|track| track.is_none_or(|track| state.project.track(track).is_none()))
                })
            })
        {
            self.interaction.time_selection = None;
            self.interaction.time_selection_project_scope = false;
            self.interaction.time_selection_gesture = None;
            self.interaction.suppress_cursor_click = false;
            return EditCursorTick {
                structural_changed: true,
                pulse_changed: lock_pulse_changed,
            };
        }
        if self
            .interaction
            .time_selection
            .is_some_and(|selection| selection.anchor_frame != selection.end_frame)
        {
            return EditCursorTick {
                structural_changed,
                pulse_changed: lock_pulse_changed,
            };
        }
        // A completed range belongs to Arrangement even while Console is shown.
        // Its stale-source checks above still run; hidden point cursors need no pulse.
        // A point cursor hidden behind a rectangle play start needs no pulse either.
        let point_pulse_changed = self.mode == EditorMode::Arrangement
            && !self.interaction.play_start_at_beginning
            && self.selected_arrangement_play_start().is_none()
            && self
                .interaction
                .edit_cursor
                .as_mut()
                .is_some_and(|cursor| cursor.pulse(now, active_theme));
        EditCursorTick {
            structural_changed,
            pulse_changed: lock_pulse_changed || point_pulse_changed,
        }
    }
}
