//! Locked play-start marker dragging, ruler placement, and lock/unlock gestures.

use super::{EditCursor, UNRESOLVED_PULSE_COLOR};
use crate::editor::{EditorMode, EditorView, viewport::Viewport};
use crate::theme;
use gpui::{Bounds, Context, Modifiers, Pixels, Point};
use std::time::Instant;

const LOCKED_DRAG_THRESHOLD_PX: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LockedPlayStartDragKind {
    Marker { allow_unlock_on_click: bool },
    RulerPlace { started_at_beginning: bool },
}

#[derive(Clone, Copy, Debug)]
pub(in crate::editor) struct LockedPlayStartDrag {
    generation: u64,
    viewport: Viewport,
    timeline_left: f32,
    timeline_width: f32,
    pointer_down: Point<Pixels>,
    last_pointer: Point<Pixels>,
    preview_frame: u64,
    pulse_started: Instant,
    moved: bool,
    click_disqualified: bool,
    kind: LockedPlayStartDragKind,
}

impl EditorView {
    pub(in crate::editor) fn valid_locked_play_start(&self) -> Option<EditCursor> {
        if let Some(drag) = self.interaction.locked_play_start_drag
            && matches!(drag.kind, LockedPlayStartDragKind::RulerPlace { .. })
            && self.locked_play_start_drag_valid(drag)
        {
            let mut cursor = self
                .interaction
                .locked_play_start
                .filter(|cursor| self.cursor_is_current(*cursor))
                .unwrap_or(EditCursor {
                    track: None,
                    frame: drag.preview_frame,
                    generation: drag.generation,
                    pulse_color: UNRESOLVED_PULSE_COLOR,
                    pulse_started: drag.pulse_started,
                });
            cursor.track = None;
            cursor.frame = drag.preview_frame;
            return Some(cursor);
        }
        self.interaction
            .locked_play_start
            .filter(|cursor| self.cursor_is_current(*cursor))
            .map(|mut cursor| {
                if let Some(drag) = self.interaction.locked_play_start_drag
                    && drag.moved
                    && matches!(drag.kind, LockedPlayStartDragKind::Marker { .. })
                    && self.locked_play_start_drag_valid(drag)
                {
                    cursor.frame = drag.preview_frame;
                }
                cursor
            })
    }

    pub(in crate::editor) fn locked_play_start_drag_active(&self) -> bool {
        self.interaction.locked_play_start_drag.is_some()
    }

    pub(in crate::editor) fn ruler_locked_play_start_drag_active(&self) -> bool {
        self.interaction.locked_play_start_drag.is_some_and(|drag| {
            matches!(drag.kind, LockedPlayStartDragKind::RulerPlace { .. })
                && self.locked_play_start_drag_valid(drag)
        })
    }

    pub(in crate::editor) fn cancel_locked_play_start_drag(&mut self) -> bool {
        self.interaction.locked_play_start_drag.take().is_some()
    }

    pub(in crate::editor) fn cancel_locked_play_start_drag_on_ruler_change(
        &mut self,
        bounds: Bounds<Pixels>,
    ) -> bool {
        if self.interaction.locked_play_start_drag.is_some_and(|drag| {
            drag.timeline_left != f32::from(bounds.origin.x)
                || drag.timeline_width != f32::from(bounds.size.width)
        }) {
            self.interaction.locked_play_start_drag = None;
            return true;
        }
        false
    }

    pub(super) fn locked_play_start_drag_modifiers(modifiers: Modifiers) -> bool {
        !modifiers.modified() || modifiers == Modifiers::secondary_key()
    }

    fn ruler_locked_play_start_modifiers(modifiers: Modifiers) -> bool {
        modifiers.alt
            && Self::locked_play_start_drag_modifiers(Modifiers {
                alt: false,
                ..modifiers
            })
    }

    fn play_start_interaction_available(&self, cx: &Context<Self>) -> bool {
        self.mode == EditorMode::Arrangement
            && !self.has_blocking_overlay()
            && !self.tracks.name.is_editing()
            && self.interaction.clip_name_edit.is_none()
            && !self.timeline_nav.sections.naming()
            && !self.timeline_nav.sections.held()
            && !self.timeline_nav.locators.naming()
            && !self.project_tempo_editing(cx)
            && !self.gain_numeric_editing(cx)
            && !self.clip_numeric_editing(cx)
            && !self.device_panel.sampler_parameter.numeric_draft_active()
            && !self.tracks.gain_controls.has_pending_draft(cx)
            && crate::editor::device_panel::pending_send(self, cx).is_none()
            && !self.persistence.opening_project
            && !self.persistence.project_open.busy()
            && self.persistence.pending_open_path.is_none()
            && !self.persistence.close_prompt_open
            && !self.persistence.save_dialog_open
            && !self.persistence.export_dialog_open
            && !self.device_panel.preset_dialog_open
            && self.interaction.pointer_down.is_none()
            && !self.tracks.gain_lane.pointer_is_active()
            && !self.tracks.automation_view.devices.pointer_active()
            && !self.device_panel.project_spectrum.resize_is_active()
            && !self.audio_detail.detail_resize.is_active()
            && !self.device_panel.navigation.is_active()
            && self.interaction.time_selection_gesture.is_none()
            && self.interaction.time_range_move_gesture.is_none()
            && self.interaction.arrangement_pan.is_none()
            && self.interaction.active_clip_drag.is_none()
            && self.browser.active_audio_drag.is_none()
            && self.device_panel.active_native_drag.is_none()
            && self.interaction.active_trim_drag.is_none()
            && self.midi_editor.active_trim_drag.is_none()
            && self.interaction.active_fade_drag.is_none()
            && self.interaction.clip_paint_gesture.is_none()
            && self.interaction.loop_rail_gesture.is_none()
            && !self.locked_play_start_drag_active()
            && !self.scrub_active()
            && !self.track_resize_active()
            && !self.track_reorder_active()
            && !cx.has_active_drag()
    }

    fn play_start_marker_available(&self, cx: &Context<Self>) -> bool {
        !self.interaction.play_start_at_beginning && self.play_start_interaction_available(cx)
    }

    pub(super) fn locked_play_start_drag_valid(&self, drag: LockedPlayStartDrag) -> bool {
        let kind_valid = match drag.kind {
            LockedPlayStartDragKind::Marker { .. } => {
                !self.interaction.play_start_at_beginning
                    && self
                        .interaction
                        .locked_play_start
                        .is_some_and(|cursor| self.cursor_is_current(cursor))
            }
            LockedPlayStartDragKind::RulerPlace {
                started_at_beginning,
            } => self.interaction.play_start_at_beginning == started_at_beginning,
        };
        kind_valid
            && self.mode == EditorMode::Arrangement
            && !self.has_blocking_overlay()
            && !self.timeline_nav.locators.naming()
            && !self.timeline_nav.sections.held()
            && !self.persistence.opening_project
            && !self.persistence.project_open.busy()
            && self.persistence.pending_open_path.is_none()
            && !self.persistence.close_prompt_open
            && !self.persistence.save_dialog_open
            && !self.persistence.export_dialog_open
            && !self.device_panel.preset_dialog_open
            && drag.generation == self.project_generation
            && self
                .state
                .as_ref()
                .is_some_and(|state| self.visible_viewport(state.timeline_frames) == drag.viewport)
    }

    fn locked_play_start_drag_frame(
        &self,
        pointer_x: f32,
        timeline_left: f32,
        timeline_width: f32,
        viewport: Viewport,
        free: bool,
    ) -> Option<u64> {
        let state = self.state.as_ref()?;
        let viewport_end = viewport.end()?;
        let candidate = crate::editor::seek::pointer_to_frame(
            pointer_x,
            timeline_left,
            timeline_width,
            viewport,
        )?;
        let frame = self
            .timeline_nav
            .snap_grid
            .with_platform_modifier(free)
            .snap_frame(&state.project, candidate, viewport, timeline_width)?;
        Some(frame.clamp(viewport.start, viewport_end))
    }

    pub(in crate::editor) fn begin_ruler_locked_play_start_drag(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        viewport: Viewport,
        bounds: Bounds<Pixels>,
        cx: &Context<Self>,
    ) -> bool {
        if !self.play_start_interaction_available(cx)
            || !Self::ruler_locked_play_start_modifiers(modifiers)
            || !f32::from(position.x).is_finite()
            || !f32::from(position.y).is_finite()
        {
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        if self.visible_viewport(state.timeline_frames) != viewport
            || self.timeline_ruler_bounds() != Some(bounds)
        {
            return false;
        }
        let timeline_left = f32::from(bounds.origin.x);
        let timeline_width = f32::from(bounds.size.width);
        if !timeline_left.is_finite() || !timeline_width.is_finite() || timeline_width <= 0.0 {
            return false;
        }
        let Some(preview_frame) = self.locked_play_start_drag_frame(
            f32::from(position.x),
            timeline_left,
            timeline_width,
            viewport,
            modifiers.secondary(),
        ) else {
            return false;
        };
        self.clear_timeline_cursor_hover(None);
        self.interaction.locked_play_start_drag = Some(LockedPlayStartDrag {
            generation: self.project_generation,
            viewport,
            timeline_left,
            timeline_width,
            pointer_down: position,
            last_pointer: position,
            preview_frame,
            pulse_started: Instant::now(),
            moved: true,
            click_disqualified: true,
            kind: LockedPlayStartDragKind::RulerPlace {
                started_at_beginning: self.interaction.play_start_at_beginning,
            },
        });
        true
    }

    pub(super) fn begin_locked_play_start_drag(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        cx: &Context<Self>,
    ) -> bool {
        if !self.play_start_marker_available(cx)
            || !Self::locked_play_start_drag_modifiers(modifiers)
            || !f32::from(position.x).is_finite()
            || !f32::from(position.y).is_finite()
        {
            return false;
        }
        let Some(locked) = self
            .interaction
            .locked_play_start
            .filter(|cursor| self.cursor_is_current(*cursor))
        else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(bounds) = self.timeline_ruler_bounds() else {
            return false;
        };
        let timeline_left = f32::from(bounds.origin.x);
        let timeline_width = f32::from(bounds.size.width);
        if !timeline_left.is_finite() || !timeline_width.is_finite() || timeline_width <= 0.0 {
            return false;
        }
        let viewport = self.visible_viewport(state.timeline_frames);
        self.clear_timeline_cursor_hover(None);
        self.interaction.locked_play_start_drag = Some(LockedPlayStartDrag {
            generation: self.project_generation,
            viewport,
            timeline_left,
            timeline_width,
            pointer_down: position,
            last_pointer: position,
            preview_frame: locked.frame,
            pulse_started: locked.pulse_started,
            moved: false,
            click_disqualified: false,
            kind: LockedPlayStartDragKind::Marker {
                allow_unlock_on_click: modifiers == Modifiers::default(),
            },
        });
        true
    }

    pub(in crate::editor) fn update_locked_play_start_drag(
        &mut self,
        position: Point<Pixels>,
        free: bool,
    ) -> bool {
        let Some(mut drag) = self.interaction.locked_play_start_drag else {
            return false;
        };
        if !self.locked_play_start_drag_valid(drag)
            || !f32::from(position.x).is_finite()
            || !f32::from(position.y).is_finite()
        {
            self.interaction.locked_play_start_drag = None;
            return true;
        }
        let delta_x = f32::from(position.x - drag.pointer_down.x);
        let delta_y = f32::from(position.y - drag.pointer_down.y);
        let was_moved = drag.moved;
        let previous_preview = drag.preview_frame;
        drag.last_pointer = position;
        drag.moved |= delta_x.abs() >= LOCKED_DRAG_THRESHOLD_PX;
        drag.click_disqualified |= drag.moved || delta_y.abs() >= LOCKED_DRAG_THRESHOLD_PX;
        if drag.moved
            && let Some(frame) = self.locked_play_start_drag_frame(
                f32::from(position.x),
                drag.timeline_left,
                drag.timeline_width,
                drag.viewport,
                free,
            )
        {
            drag.preview_frame = frame;
        }
        self.interaction.locked_play_start_drag = Some(drag);
        drag.moved != was_moved || drag.preview_frame != previous_preview
    }

    pub(in crate::editor) fn refresh_locked_play_start_drag_modifiers(
        &mut self,
        modifiers: Modifiers,
    ) -> bool {
        let Some(drag) = self.interaction.locked_play_start_drag else {
            return false;
        };
        if !drag.moved {
            return false;
        }
        self.update_locked_play_start_drag(drag.last_pointer, modifiers.secondary())
    }

    pub(in crate::editor) fn finish_locked_play_start_drag(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
    ) -> bool {
        if self.interaction.locked_play_start_drag.is_none() {
            return false;
        }
        let _ = self.update_locked_play_start_drag(position, modifiers.secondary());
        let Some(drag) = self.interaction.locked_play_start_drag.take() else {
            return true;
        };
        if !self.locked_play_start_drag_valid(drag) {
            return true;
        }
        match drag.kind {
            LockedPlayStartDragKind::RulerPlace { .. } => {
                self.interaction.play_start_at_beginning = false;
                self.interaction.escape_stop_armed = false;
                if let Some(locked) = self
                    .interaction
                    .locked_play_start
                    .filter(|cursor| self.cursor_is_current(*cursor))
                {
                    self.interaction.locked_play_start = Some(EditCursor {
                        track: None,
                        frame: drag.preview_frame,
                        ..locked
                    });
                } else {
                    self.interaction.locked_play_start = Some(EditCursor {
                        track: None,
                        frame: drag.preview_frame,
                        generation: self.project_generation,
                        pulse_color: UNRESOLVED_PULSE_COLOR,
                        pulse_started: drag.pulse_started,
                    });
                }
                true
            }
            LockedPlayStartDragKind::Marker {
                allow_unlock_on_click,
            } => {
                if drag.moved {
                    if let Some(locked) = self.interaction.locked_play_start.as_mut() {
                        locked.track = None;
                        locked.frame = drag.preview_frame;
                        self.interaction.escape_stop_armed = false;
                        return true;
                    }
                    return false;
                }
                if !drag.click_disqualified
                    && allow_unlock_on_click
                    && modifiers == Modifiers::default()
                {
                    self.interaction.locked_play_start = None;
                    return true;
                }
                false
            }
        }
    }

    pub(in crate::editor) fn pointer_hits_bottom_play_start_marker(
        &self,
        position: Point<Pixels>,
        modifiers: Modifiers,
    ) -> bool {
        if self.mode != EditorMode::Arrangement || self.interaction.play_start_at_beginning {
            return false;
        }
        let modifiers_ok = if self.valid_locked_play_start().is_some() {
            Self::locked_play_start_drag_modifiers(modifiers)
        } else {
            modifiers == Modifiers::default()
        };
        modifiers_ok
            && self
                .interaction
                .bottom_play_start_marker_bounds
                .get()
                .is_some_and(|bounds| bounds.contains(&position))
    }

    pub(in crate::editor) fn handle_arrangement_play_start_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // Plain `u` plays a note while the computer keyboard is on.
        let from_anywhere = event.keystroke.modifiers == Modifiers::secondary_key();
        if event.keystroke.key != "u"
            || (!from_anywhere
                && (event.keystroke.modifiers != Modifiers::default()
                    || self.recording.computer_keyboard.enabled))
            || !self.focus.is_focused(window)
            || window.context_stack().iter().any(|context| {
                context.contains("hex_text_editing") || context.contains("hex_text_input")
            })
            || self.state.is_none()
            || !self.play_start_interaction_available(cx)
        {
            return false;
        }
        if event.is_held {
            return true;
        }
        let _scope = crate::diagnostics::action_scope(cx, "hex_editor::UnlockArrangementPlayStart");
        if self.interaction.locked_play_start.take().is_some() {
            cx.notify();
        }
        true
    }

    /// Lock the play start at the current cursor and play from it, also when
    /// playback already runs. Returns whether the key was handled.
    pub(in crate::editor) fn lock_play_start_and_play(
        &mut self,
        clip_cursor: Option<u64>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.state.is_none() || !self.play_start_interaction_available(cx) {
            return false;
        }
        let _scope =
            crate::diagnostics::action_scope(cx, "hex_editor::LockArrangementPlayStartAndPlay");
        let frame = self.unpinned_playback_start_frame(None, clip_cursor);
        self.interaction.play_start_at_beginning = false;
        self.interaction.escape_stop_armed = false;
        self.interaction.locked_play_start = Some(EditCursor {
            pulse_color: theme::locked_time_position_marker_color(&*cx, 0.0),
            ..EditCursor::new(None, frame, self.project_generation)
        });
        self.play_from(frame);
        cx.notify();
        true
    }

    pub(in crate::editor) fn lock_play_start(
        &mut self,
        clip_editor_start: Option<u64>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.play_start_marker_available(cx) {
            return false;
        }
        if clip_editor_start.is_some() || self.normalized_time_selection().is_none() {
            // Pin the active transport frame without editing the clip.
            let clip_start = clip_editor_start.or_else(|| {
                self.selected_clip
                    .and_then(|_| self.selected_arrangement_play_start())
                    .map(|_| self.playback_start_frame())
            });
            let point = clip_start
                .map(|frame| EditCursor::new(None, frame, self.project_generation))
                .or_else(|| {
                    self.interaction
                        .edit_cursor
                        .filter(|cursor| self.cursor_is_current(*cursor))
                });
            self.interaction.locked_play_start = point.map(|point| EditCursor {
                pulse_color: theme::locked_time_position_marker_color(&*cx, 0.0),
                pulse_started: Instant::now(),
                ..point
            });
        }
        cx.notify();
        true
    }
}
