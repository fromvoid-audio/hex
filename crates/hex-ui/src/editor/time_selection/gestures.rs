//! Time-selection state queries and pointer selection gesture lifecycle.

use super::hit_test::lane_contains;
use super::*;
use crate::editor::{
    EditorMode,
    edit_cursor::{EditCursor, POINT_CLICK_SLOP_PX},
    scrub::RulerClick,
};

impl EditorView {
    pub(in crate::editor) fn time_selection_monitor(&self) -> Option<&TimeSelectionGesture> {
        let gesture = self.interaction.time_selection_gesture.as_ref()?;
        (gesture.generation == self.project_generation
            && gesture.revision == self.state.as_ref()?.revision)
            .then_some(gesture)
    }

    /// A replacement range inherits the previous analyzer input before the
    /// new selection intent retires the completed range.
    fn begin_range_selection_intent(&mut self) -> std::rc::Rc<[u64]> {
        let ids = self.project_spectrum_ids().into();
        self.advance_selection_intent();
        ids
    }

    /// Actual selection choices supersede pending ACK side effects, even when
    /// the user returns to identical coordinates. Exhaustion stays invalid for
    /// this view's lifetime; never reuse an epoch or cancel the canonical edit.
    pub(in super::super) fn advance_selection_intent(&mut self) {
        self.interaction.time_duplicates.clear();
        self.reset_loop_run();
        self.clear_range_spectrum_source();
        self.clear_mirrored_clip_range();
        self.interaction.play_start_at_beginning = false;
        self.interaction.escape_stop_armed = false;
        if self
            .interaction
            .edit_cursor
            .is_some_and(|cursor| cursor.track.is_none())
        {
            self.interaction.edit_cursor = None;
        }
        self.interaction.selection_intent_epoch = self
            .interaction
            .selection_intent_epoch
            .and_then(|epoch| epoch.checked_add(1));
    }

    pub(in super::super) fn normalized_time_selection(&self) -> Option<hex_project::TimeRange> {
        let selection = self.interaction.time_selection?;
        if selection.anchor_frame == selection.end_frame {
            return None;
        }
        let state = self.state.as_ref()?;
        let tracks = if self.interaction.time_selection_project_scope {
            state
                .project
                .tracks()
                .iter()
                .map(|track| track.id())
                .collect()
        } else {
            let (first, last) = self.time_selection_track_indices()?;
            state.project.tracks()[first..=last]
                .iter()
                .map(|track| track.id())
                .filter(|id| self.arrangement_track_visible(*id))
                .collect()
        };
        hex_project::TimeRange::new(
            tracks,
            selection.anchor_frame.min(selection.end_frame),
            selection.anchor_frame.max(selection.end_frame),
        )
        .ok()
    }

    /// Only a selection confined to a group lane represents its whole subtree.
    /// Rectangles spanning several lanes retain their visible-row semantics.
    pub(in crate::editor) fn selected_group_lane(&self) -> Option<TrackId> {
        let selection = self.interaction.time_selection?;
        let id = selection.anchor_track?;
        if self.interaction.time_selection_project_scope || selection.end_track != Some(id) {
            return None;
        }
        self.state
            .as_ref()?
            .project
            .track(id)?
            .is_group()
            .then_some(id)
    }

    /// The time of a range drawn in Main, which selects scenes and no tracks.
    pub(in crate::editor) fn scene_time_range(&self) -> Option<(u64, u64)> {
        let selection = self.interaction.time_selection?;
        (!self.interaction.time_selection_project_scope
            && selection.anchor_track.is_none()
            && selection.end_track.is_none()
            && selection.anchor_frame != selection.end_frame)
            .then(|| {
                (
                    selection.anchor_frame.min(selection.end_frame),
                    selection.anchor_frame.max(selection.end_frame),
                )
            })
    }

    /// The selected time for commands that need a span and no track content,
    /// such as Play, loop, zoom and export.
    pub(in crate::editor) fn selected_time_span(&self) -> Option<(u64, u64)> {
        self.scene_time_range().or_else(|| {
            self.normalized_time_selection()
                .map(|range| (range.start(), range.end()))
        })
    }

    /// Why a track command cannot use the current range.
    pub(in crate::editor) fn range_without_tracks_reason(&self) -> &'static str {
        if self.scene_time_range().is_some() {
            "this range selects scenes · drag a beat ruler to select time on every track"
        } else {
            "time selection no longer belongs to current tracks"
        }
    }

    pub(in crate::editor) fn group_edit_tracks(&self, group: TrackId) -> Option<Vec<TrackId>> {
        let project = &self.state.as_ref()?.project;
        let span = project.track_hierarchy().ok()?.row(group)?.subtree_range();
        Some(
            project
                .tracks()
                .get(span)?
                .iter()
                .map(|track| track.id())
                .collect(),
        )
    }

    /// Keep the group row as the transfer anchor, including when descendants
    /// are folded. Output mute and visual selection still use the lane alone.
    pub(in crate::editor) fn content_time_selection(&self) -> Option<hex_project::TimeRange> {
        let range = self.normalized_time_selection()?;
        let Some(group) = self.selected_group_lane() else {
            return Some(range);
        };
        hex_project::TimeRange::new(self.group_edit_tracks(group)?, range.start(), range.end()).ok()
    }

    /// A Shift-click can extend only a live cursor in the current document.
    pub(super) fn time_selection_cursor_anchor(&self, extend: bool) -> Option<EditCursor> {
        if !extend {
            return None;
        }
        self.interaction.edit_cursor.filter(|cursor| {
            cursor.generation == self.project_generation
                && self.state.as_ref().is_some_and(|state| {
                    cursor
                        .track
                        .is_some_and(|track| state.project.track(track).is_some())
                })
        })
    }

    pub(in crate::editor) fn range_input_available(&self) -> bool {
        self.mode == EditorMode::Arrangement
            && (!self.tracks.automation_view.enabled || self.arrangement_range_override_held())
            && self.interaction.clip_name_edit.is_none()
            && !self.timeline_nav.sections.naming()
            && !self.tracks.name.is_editing()
            && !self.has_blocking_overlay()
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open
            && !self.persistence.save_dialog_open
            && !self.persistence.export_dialog_open
            && self.interaction.active_clip_drag.is_none()
            && self.browser.active_audio_drag.is_none()
            && self.device_panel.active_native_drag.is_none()
            && self.interaction.active_trim_drag.is_none()
            && self.interaction.active_fade_drag.is_none()
            && self.midi_editor.active_trim_drag.is_none()
    }

    /// Select an exact captured extent without snapping, seeking or an edit.
    /// This is the same project-scope selection/cursor owner as Main painting;
    /// normal tracks come from canonical order, never the focused display list.
    pub(in super::super) fn select_project_time_range(
        &mut self,
        start: u64,
        end: u64,
        generation: u64,
        revision: u64,
    ) -> bool {
        if start >= end
            || generation != self.project_generation
            || !self.range_input_available()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.time_range_move_gesture.is_some()
            || self.timeline_nav.sections.held()
            || self.interaction.loop_rail_gesture.is_some()
            || self.locked_play_start_drag_active()
            || self.interaction.arrangement_pan.is_some()
        {
            return false;
        }
        let Some(state) = self
            .state
            .as_ref()
            .filter(|state| state.revision == revision)
        else {
            return false;
        };
        let (Some(first), Some(last)) = (
            state.project.tracks().first(),
            state.project.tracks().last(),
        ) else {
            return false;
        };
        let selection = TimeSelection {
            anchor_track: Some(first.id()),
            end_track: Some(last.id()),
            anchor_frame: start,
            end_frame: end,
        };
        self.advance_selection_intent();
        self.retire_section_pointer_context_for_range();
        self.interaction.time_selection_project_scope = true;
        self.interaction.time_selection = Some(selection);
        self.interaction.edit_cursor = Some(EditCursor {
            track: selection.anchor_track,
            frame: start,
            generation,
            pulse_color: super::super::edit_cursor::UNRESOLVED_PULSE_COLOR,
            pulse_started: Instant::now(),
        });
        self.selected_clip = None;
        self.interaction.suppress_cursor_click = true;
        true
    }

    pub(in super::super) fn begin_main_time_selection_gesture(
        &mut self,
        x: f32,
        y: f32,
        free: bool,
        extend: bool,
    ) -> bool {
        self.interaction.suppress_cursor_click = false;
        if !self.range_input_available() {
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let first_track = state.project.tracks().first().map(|track| track.id());
        let last_track = state.project.tracks().last().map(|track| track.id());
        let Some(lane) = self.timeline_caches.main_track_lane_bounds.filter(|lane| {
            self.timeline_caches.main_track_lane_epoch
                == self.timeline_caches.drag_layout_generation
                && lane_contains(x, y, *lane)
        }) else {
            return false;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        let Some(frame) = super::super::seek::pointer_to_frame(x, lane.left, lane.width, viewport)
        else {
            return false;
        };
        let Some(frame) = self
            .timeline_nav
            .snap_grid
            .with_platform_modifier(free)
            .snap_frame(&state.project, frame, viewport, lane.width)
        else {
            return false;
        };
        let mute_brush = self.interaction.mute_brush_key_held;
        let extend = extend && !mute_brush;
        let anchor = self
            .time_selection_cursor_anchor(extend)
            .or_else(|| extend.then(|| self.project_point_cursor()).flatten());
        let main_lane_click_beat = (!extend && !self.arrangement_range_override_held())
            .then(|| self.section_pointer(x, y, free))
            .flatten();
        let generation = self.project_generation;
        let revision = state.revision;
        self.clear_automation_range();
        let selection = TimeSelection {
            anchor_track: first_track,
            end_track: last_track,
            anchor_frame: anchor.map_or(frame, |cursor| cursor.frame),
            end_frame: frame,
        };
        let spectrum_ids = self.begin_range_selection_intent();
        self.interaction.time_selection_project_scope = true;
        self.interaction.edit_cursor = Some(anchor.unwrap_or(EditCursor {
            track: first_track,
            frame,
            generation,
            pulse_color: super::super::edit_cursor::UNRESOLVED_PULSE_COLOR,
            pulse_started: Instant::now(),
        }));
        self.interaction.time_selection = Some(selection);
        self.interaction.time_selection_gesture = Some(TimeSelectionGesture {
            monitor_track: self.selected_track,
            spectrum_ids,
            selection,
            generation,
            revision,
            moved: anchor.is_some(),
            tail_press: None,
            locator_strip_press: false,
            ruler_click: None,
            scenes: !mute_brush,
            main_lane_click_beat,
            pointer_x: x,
            pointer_y: y,
            free_modifier: free,
            mute_brush,
            last_tick: Instant::now(),
        });
        self.selected_clip = None;
        if anchor.is_some() && !mute_brush {
            self.enter_scene_range(selection);
        }
        true
    }

    /// Keep only the time of a range drawn in Main. Without tracks no clip,
    /// automation or track command can reach ordinary content through it.
    pub(in crate::editor) fn enter_scene_range(&mut self, selection: TimeSelection) {
        let selection = TimeSelection {
            anchor_track: None,
            end_track: None,
            ..selection
        };
        self.interaction.time_selection_project_scope = false;
        self.interaction.time_selection = Some(selection);
        if let Some(gesture) = self.interaction.time_selection_gesture.as_mut() {
            gesture.selection = selection;
        }
        self.interaction.edit_cursor = Some(EditCursor {
            track: None,
            frame: selection.anchor_frame,
            generation: self.project_generation,
            pulse_color: super::super::edit_cursor::UNRESOLVED_PULSE_COLOR,
            pulse_started: Instant::now(),
        });
        self.interaction.edit_cursor_in_selected_clip = None;
        self.interaction.loop_start_over_clip = None;
        self.clear_track_context_for_range();
        self.device_panel.main_selected = Some(self.project_generation);
    }

    /// A range that no single track owns leaves no track or clip selected.
    fn clear_track_context_for_range(&mut self) {
        self.selected_clip = None;
        self.selected_track = None;
        self.session_grid.focused_return = None;
        self.device_panel.main_selected = None;
        self.audio_detail.detail_context = None;
        self.tracks.selection = Default::default();
        self.cancel_midi_note_gesture();
    }

    pub(in super::super) fn begin_locator_strip_time_selection_gesture(
        &mut self,
        x: f32,
        y: f32,
        bounds: gpui::Bounds<gpui::Pixels>,
        free: bool,
        extend: bool,
    ) -> bool {
        self.interaction.suppress_cursor_click = false;
        if self.mode != EditorMode::Arrangement
            || self.has_blocking_overlay()
            || self.interaction.clip_name_edit.is_some()
            || self.timeline_nav.sections.naming()
            || self.tracks.name.is_editing()
            || self.timeline_nav.locators.naming()
            || self.timeline_nav.locators.is_dragging()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.device_panel.preset_dialog_open
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.interaction.clip_paint_gesture.is_some()
            || self.interaction.loop_rail_gesture.is_some()
            || self.locked_play_start_drag_active()
            || self.scrub_active()
            || self.interaction.arrangement_pan.is_some()
            || self.timeline_nav.sections.held()
            || self.track_resize_active()
            || self.track_reorder_active()
            || !x.is_finite()
            || !y.is_finite()
        {
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        let Some(frame) = self.snapped_timeline_frame(x, bounds, viewport, free) else {
            return false;
        };
        let first_track = state.project.tracks().first().map(|track| track.id());
        let last_track = state.project.tracks().last().map(|track| track.id());
        let generation = self.project_generation;
        let revision = state.revision;
        self.clear_timeline_cursor_hover(None);
        self.timeline_nav.locators.clear_selected();
        self.interaction.duplicate_intent.cancel_chain();
        let mute_brush = self.interaction.mute_brush_key_held;
        let extend = extend && !mute_brush;
        if self.tracks.automation_view.enabled && !self.arrangement_range_override_held() {
            self.place_automation_edit_cursor(frame);
            return true;
        }
        let (Some(first_track), Some(last_track)) = (first_track, last_track) else {
            self.clear_automation_range();
            self.retire_section_pointer_context_for_range();
            self.advance_selection_intent();
            self.interaction.edit_cursor = Some(EditCursor {
                track: None,
                frame,
                generation,
                pulse_color: super::super::edit_cursor::UNRESOLVED_PULSE_COLOR,
                pulse_started: Instant::now(),
            });
            self.interaction.edit_cursor_in_selected_clip = None;
            self.interaction.loop_start_over_clip = None;
            self.interaction.time_selection = None;
            self.interaction.time_selection_project_scope = false;
            self.selected_clip = None;
            self.selected_track = None;
            self.session_grid.focused_return = None;
            self.device_panel.main_selected = None;
            self.audio_detail.detail_context = None;
            self.tracks.selection = Default::default();
            self.cancel_midi_note_gesture();
            return true;
        };
        let anchor = self
            .time_selection_cursor_anchor(extend)
            .or_else(|| extend.then(|| self.project_point_cursor()).flatten());
        self.clear_automation_range();
        self.retire_section_pointer_context_for_range();
        let selection = TimeSelection {
            anchor_track: Some(first_track),
            end_track: Some(last_track),
            anchor_frame: anchor.map_or(frame, |cursor| cursor.frame),
            end_frame: frame,
        };
        let spectrum_ids = self.begin_range_selection_intent();
        self.interaction.time_selection_project_scope = true;
        self.interaction.edit_cursor = Some(match anchor {
            Some(mut cursor) => {
                cursor.track = Some(first_track);
                cursor
            }
            None => EditCursor {
                track: Some(first_track),
                frame,
                generation,
                pulse_color: super::super::edit_cursor::UNRESOLVED_PULSE_COLOR,
                pulse_started: Instant::now(),
            },
        });
        self.interaction.edit_cursor_in_selected_clip = None;
        self.interaction.loop_start_over_clip = None;
        self.interaction.time_selection = Some(selection);
        self.interaction.time_selection_gesture = Some(TimeSelectionGesture {
            monitor_track: self.selected_track,
            spectrum_ids,
            selection,
            generation,
            revision,
            moved: anchor.is_some(),
            tail_press: None,
            locator_strip_press: true,
            ruler_click: None,
            scenes: false,
            main_lane_click_beat: None,
            pointer_x: x,
            pointer_y: y,
            free_modifier: free,
            mute_brush,
            last_tick: Instant::now(),
        });
        self.clear_track_context_for_range();
        true
    }

    pub(in super::super) fn prepare_tail_time_selection(
        &mut self,
        x: f32,
        y: f32,
        lane: super::super::drag::LaneBounds,
        free: bool,
    ) -> bool {
        self.prepare_project_range(x, y, lane, free, None)
    }

    /// Both beat rulers draw the same project range on the top ruler's
    /// projection. An empty project falls back to the seconds row gesture.
    pub(in super::super) fn prepare_ruler_time_selection(
        &mut self,
        x: f32,
        y: f32,
        free: bool,
        click: RulerClick,
    ) -> bool {
        let Some(lane) = self.ruler_range_lane() else {
            return false;
        };
        if !self.prepare_project_range(x, y, lane, free, Some(click)) {
            return false;
        }
        self.clear_timeline_cursor_hover(None);
        true
    }

    pub(in super::super) fn ruler_range_lane(&self) -> Option<super::super::drag::LaneBounds> {
        let bounds = self.timeline_ruler_bounds()?;
        Some(super::super::drag::LaneBounds {
            left: f32::from(bounds.origin.x),
            width: f32::from(bounds.size.width),
            top: f32::from(bounds.origin.y),
            height: f32::from(bounds.size.height),
        })
    }

    fn prepare_project_range(
        &mut self,
        x: f32,
        y: f32,
        lane: super::super::drag::LaneBounds,
        free: bool,
        ruler_click: Option<RulerClick>,
    ) -> bool {
        if !self.range_input_available()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.time_range_move_gesture.is_some()
            || self.timeline_nav.sections.held()
            || self.interaction.loop_rail_gesture.is_some()
            || self.locked_play_start_drag_active()
            || self.interaction.arrangement_pan.is_some()
            || self.scrub_active()
            || self.track_resize_active()
            || self.track_reorder_active()
            || self.interaction.clip_paint_gesture.is_some()
        {
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let (Some(first), Some(last)) = (
            state.project.tracks().first(),
            state.project.tracks().last(),
        ) else {
            return false;
        };
        let Some(frame) = self.cursor_frame_at(x, lane, free) else {
            return false;
        };
        self.interaction.time_selection_gesture = Some(TimeSelectionGesture {
            monitor_track: self.selected_track,
            spectrum_ids: self.project_spectrum_ids().into(),
            selection: TimeSelection {
                anchor_track: Some(first.id()),
                end_track: Some(last.id()),
                anchor_frame: frame,
                end_frame: frame,
            },
            generation: self.project_generation,
            revision: state.revision,
            moved: false,
            tail_press: Some((x, y)),
            locator_strip_press: false,
            ruler_click,
            scenes: false,
            main_lane_click_beat: None,
            pointer_x: x,
            pointer_y: y,
            free_modifier: free,
            mute_brush: ruler_click.is_none() && self.interaction.mute_brush_key_held,
            last_tick: Instant::now(),
        });
        true
    }

    pub(in super::super) fn begin_time_selection_gesture(
        &mut self,
        x: f32,
        y: f32,
        free: bool,
        extend: bool,
    ) -> bool {
        self.interaction.suppress_cursor_click = false;
        if self.mode != EditorMode::Arrangement
            || self.has_blocking_overlay()
            || self.interaction.clip_name_edit.is_some()
            || self.timeline_nav.sections.naming()
            || self.timeline_nav.locators.naming()
            || self.tracks.name.is_editing()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.locked_play_start_drag_active()
        {
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some((track, lane)) = self.visible_lane_at(x, y) else {
            return false;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        let Some(frame) = super::super::seek::pointer_to_frame(x, lane.left, lane.width, viewport)
        else {
            return false;
        };
        let inside_selection = self.normalized_time_selection().is_some_and(|range| {
            range.tracks().contains(&track) && frame >= range.start() && frame < range.end()
        });
        let Some(frame) = self
            .timeline_nav
            .snap_grid
            .with_platform_modifier(free)
            .snap_frame(&state.project, frame, viewport, lane.width)
        else {
            return false;
        };
        let mute_brush = self.interaction.mute_brush_key_held;
        let extend = extend && !mute_brush;
        let (ordinary_handle, priority_control, _, _) =
            self.clip_pointer_handles(track, x, y, viewport, self.interaction.option_held, true);
        if !self.arrangement_range_override_held()
            && (priority_control || ((extend || !inside_selection) && ordinary_handle))
        {
            return false;
        }
        let anchor = self.time_selection_cursor_anchor(extend);
        let generation = self.project_generation;
        let revision = state.revision;
        let anchor_track = anchor.and_then(|cursor| cursor.track).unwrap_or(track);
        let subject = self.detail_clip_id();
        self.clear_automation_range();
        let selection = TimeSelection {
            anchor_track: Some(anchor_track),
            end_track: Some(track),
            anchor_frame: anchor.map_or(frame, |cursor| cursor.frame),
            end_frame: frame,
        };
        let spectrum_ids = self.begin_range_selection_intent();
        self.interaction.edit_cursor = Some(anchor.unwrap_or(EditCursor {
            track: Some(track),
            frame,
            generation,
            pulse_color: super::super::edit_cursor::UNRESOLVED_PULSE_COLOR,
            pulse_started: Instant::now(),
        }));
        self.interaction.time_selection = Some(selection);
        self.interaction.time_selection_project_scope = false;
        self.interaction.time_selection_gesture = Some(TimeSelectionGesture {
            monitor_track: self.selected_track,
            spectrum_ids,
            selection,
            generation,
            revision,
            moved: anchor.is_some(),
            tail_press: None,
            locator_strip_press: false,
            ruler_click: None,
            scenes: false,
            main_lane_click_beat: None,
            pointer_x: x,
            pointer_y: y,
            free_modifier: free,
            mute_brush,
            last_tick: Instant::now(),
        });
        self.select_lane_span(anchor_track, track);
        // The pressed clip stays the clip editor subject, not an object selection.
        let pressed = self.arrangement_clip_at(anchor_track, selection.anchor_frame, subject);
        self.set_detail_context(pressed);
        if anchor.is_some() {
            self.sync_clip_editor_time_selection(false);
        }
        self.selected_clip = None;
        self.cancel_midi_note_gesture();
        true
    }

    pub(in super::super) fn time_selection_track_indices(&self) -> Option<(usize, usize)> {
        let selection = self.interaction.time_selection?;
        let tracks = self.state.as_ref()?.project.tracks();
        if self.interaction.time_selection_project_scope {
            return Some((0, tracks.len().checked_sub(1)?));
        }
        let anchor_track = selection.anchor_track?;
        let end_track = selection.end_track?;
        let anchor = tracks.iter().position(|track| track.id() == anchor_track)?;
        let end = tracks.iter().position(|track| track.id() == end_track)?;
        Some(if anchor <= end {
            (anchor, end)
        } else {
            (end, anchor)
        })
    }

    pub(in super::super) fn update_time_selection_gesture(
        &mut self,
        x: f32,
        y: f32,
        free: bool,
    ) -> bool {
        let Some(mut gesture) = self.interaction.time_selection_gesture.clone() else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            self.interaction.time_selection_gesture = None;
            return false;
        };
        if self.mode != EditorMode::Arrangement
            || gesture.generation != self.project_generation
            || gesture.revision != state.revision
            || self.has_blocking_overlay()
            || self.interaction.clip_name_edit.is_some()
            || self.timeline_nav.sections.naming()
            || self.timeline_nav.locators.naming()
            || self.tracks.name.is_editing()
            || self.persistence.close_prompt_open
            || self.persistence.opening_project
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
        {
            self.interaction.time_selection_gesture = None;
            return false;
        }
        gesture.pointer_x = x;
        gesture.pointer_y = y;
        gesture.free_modifier = free;
        let pending_tail = gesture.tail_press.filter(|_| !gesture.moved);
        if let Some((start_x, start_y)) = pending_tail
            && (!y.is_finite()
                || f64::from(x - start_x).hypot(f64::from(y - start_y)) <= POINT_CLICK_SLOP_PX)
        {
            self.interaction.time_selection_gesture = Some(gesture);
            return false;
        }
        let Some((track, lane)) = self.time_gesture_lane_near_y(y) else {
            self.interaction.time_selection_gesture = Some(gesture);
            return false;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        let Some(frame) = super::super::seek::pointer_to_frame(x, lane.left, lane.width, viewport)
        else {
            return false;
        };
        let Some(frame) = self
            .timeline_nav
            .snap_grid
            .with_platform_modifier(free)
            .snap_frame(&state.project, frame, viewport, lane.width)
        else {
            return false;
        };
        let next = TimeSelection {
            // The first move of a Main press turns it into a scene range.
            anchor_track: gesture.selection.anchor_track.filter(|_| !gesture.scenes),
            end_track: track.filter(|_| !gesture.scenes),
            end_frame: frame,
            ..gesture.selection
        };
        if (next.anchor_frame, next.end_frame, next.end_track)
            == (
                gesture.selection.anchor_frame,
                gesture.selection.end_frame,
                gesture.selection.end_track.filter(|_| !gesture.scenes),
            )
        {
            self.interaction.time_selection_gesture = Some(gesture);
            return false;
        }
        if pending_tail.is_some() {
            self.advance_selection_intent();
            self.retire_section_pointer_context_for_range();
            self.clear_automation_range();
            self.interaction.time_selection_project_scope = true;
            self.interaction.edit_cursor = Some(EditCursor {
                track: next.anchor_track,
                frame: next.anchor_frame,
                generation: gesture.generation,
                pulse_color: super::super::edit_cursor::UNRESOLVED_PULSE_COLOR,
                pulse_started: Instant::now(),
            });
            self.interaction.edit_cursor_in_selected_clip = None;
            if gesture.ruler_click.is_some() {
                self.interaction.loop_start_over_clip = None;
                self.clear_track_context_for_range();
            }
        }
        gesture.selection = next;
        gesture.moved = true;
        gesture.main_lane_click_beat = None;
        if next.anchor_frame != next.end_frame {
            self.retire_section_pointer_context_for_range();
        }
        self.interaction.time_selection = Some(next);
        let mute_brush = gesture.mute_brush;
        let scenes = gesture.scenes;
        self.interaction.time_selection_gesture = Some(gesture);
        if scenes {
            self.enter_scene_range(next);
        }
        if !self.interaction.time_selection_project_scope
            && let (Some(anchor), Some(track)) = (next.anchor_track, track)
        {
            self.select_lane_span(anchor, track);
        }
        self.selected_clip = None;
        if !mute_brush {
            self.sync_clip_editor_time_selection(false);
        }
        true
    }

    fn apply_mute_brush_selection(&mut self, gesture: TimeSelectionGesture) {
        self.interaction.suppress_cursor_click = gesture.moved;
        if gesture.selection.anchor_frame != gesture.selection.end_frame
            && let Some(range) = self.normalized_time_selection()
            && let Some(state) = self.state.as_ref()
            && gesture.generation == self.project_generation
            && gesture.revision == state.revision
        {
            if self.activation_gesture_blocked() {
                self.error = Some("finish the current edit before changing activation".into());
            } else {
                match state.project.time_range_has_active_clips(&range) {
                    Ok(Some(any_active)) => {
                        let command = hex_project::Command::from(
                            hex_project::ClipCommand::SetTimeRangeActive {
                                range,
                                active: !any_active,
                            },
                        );
                        if self.enqueue(hex_session::service::Request::Edit(command)) {
                            self.interaction.duplicate_intent.cancel_chain();
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        self.error = Some(error.to_string().into());
                    }
                }
            }
        }
        self.interaction.time_selection = None;
        self.interaction.time_selection_project_scope = false;
        self.advance_selection_intent();
    }

    pub(in super::super) fn finish_time_selection_gesture(&mut self) -> bool {
        let Some(gesture) = self.interaction.time_selection_gesture.take() else {
            return false;
        };
        if gesture.mute_brush {
            self.apply_mute_brush_selection(gesture);
            return true;
        }
        if let Some(click) = gesture.ruler_click
            && !gesture.moved
            && let Some((x, _)) = gesture.tail_press
        {
            return self.finish_ruler_click(x, gesture.free_modifier, click);
        }
        if gesture.tail_press.is_some() && !gesture.moved {
            // The point cursor was already placed on press. Only trigger a
            // release render when arrangement sections exist so section-cursor
            // highlighting can reconcile once the gesture clears.
            return self
                .state
                .as_ref()
                .is_some_and(|state| !state.project.arrangement_sections().is_empty());
        }
        self.interaction.suppress_cursor_click = gesture.moved;
        if gesture.selection.anchor_track.is_none()
            && gesture.selection.anchor_frame == gesture.selection.end_frame
        {
            self.interaction.time_selection = None;
            self.interaction.time_selection_project_scope = false;
            // A Main drag that returned to its start leaves its point behind.
            if !(gesture.scenes && gesture.moved) {
                self.interaction.edit_cursor = None;
            }
            if !gesture.moved
                && let Some(beat) = gesture.main_lane_click_beat
            {
                self.place_section_cursor_at_main_point(beat);
            }
            return true;
        }
        if !gesture.moved
            && gesture.selection.anchor_frame == gesture.selection.end_frame
            && let Some(beat) = gesture.main_lane_click_beat
        {
            self.place_section_cursor_at_main_point(beat);
        }
        if gesture.moved {
            if gesture.selection.anchor_frame != gesture.selection.end_frame {
                self.retain_range_spectrum_source(&gesture);
            }
            self.sync_clip_editor_time_selection(true);
        }
        true
    }

    /// Cancel any in-progress time-selection or time-range-move drag gesture
    /// without discarding an already completed time selection.
    pub(in super::super) fn cancel_active_time_selection_gesture(&mut self) -> bool {
        if self.interaction.time_range_move_gesture.is_some()
            || self.interaction.time_selection_gesture.is_some()
        {
            return self.cancel_time_selection_gesture();
        }
        false
    }

    pub(in super::super) fn cancel_time_selection_gesture(&mut self) -> bool {
        let had_move = self.cancel_time_range_move_gesture();
        let cancelled = self.interaction.time_selection_gesture.take();
        let had_gesture = cancelled.is_some();
        let was_mute_brush = cancelled.is_some_and(|gesture| gesture.mute_brush);
        if had_move {
            self.advance_selection_intent();
            self.interaction.suppress_cursor_click = false;
            return true;
        }
        let previous = self.interaction.time_selection.take();
        let had_range = previous.is_some_and(|selection| {
            selection.anchor_frame != selection.end_frame
                || selection.anchor_track != selection.end_track
        });
        if had_gesture || had_range {
            self.advance_selection_intent();
        }
        if was_mute_brush {
            self.interaction.time_selection_project_scope = false;
        } else if let Some(cursor) = self.interaction.edit_cursor
            && let Some(track) = cursor.track
        {
            self.interaction.time_selection = Some(TimeSelection {
                anchor_track: Some(track),
                end_track: Some(track),
                anchor_frame: cursor.frame,
                end_frame: cursor.frame,
            });
        } else {
            self.interaction.time_selection_project_scope = false;
        }
        self.interaction.suppress_cursor_click = false;
        had_move || had_gesture || had_range
    }
}
