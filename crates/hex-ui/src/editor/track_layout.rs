//! Arrangement-only layout state; resizing never edits the project or audio.
//! Header overview has a separate transient height map: temporary resizing never
//! overwrites normal custom heights. Drag and Option-wheel use whole multiples
//! of the compact height. Option-wheel changes only the hovered row, after
//! nested controls have had a chance to consume the event, keeping the hovered
//! track's top edge stable in view. Main shares the
//! row-height and rollback map. Its top resize edge preserves the pinned bottom.
//! Stable track IDs survive topology changes. Project replacement clears both layouts.
//! Command-H toggles header-only compact track overview. Plain H belongs to this
//! workspace only while the computer MIDI keyboard is disabled and resets track
//! heights and exits overview without changing the pinned main row. Held sizing uses the shared
//! Window pointer lease; its local snapshot owns complete cancellation rollback.
use super::{
    EditorView,
    track_proposals::{Anchor, ProposalRows, TrackProposal},
    tracks::{DEFAULT_TRACK_HEADER_WIDTH, TRACK_HEADER_WIDTH, TRACK_ROW_HEIGHT},
};
use gpui::{
    Context, Div, KeyDownEvent, ListState, Modifiers, MouseButton, MouseMoveEvent, MouseUpEvent,
    ScrollWheelEvent, Window, canvas, div, prelude::*, px,
};
use hex_project::TrackId;
use std::collections::BTreeMap;

mod resize;
// Reuse the browser/workspace split's room budget. Mixer controls still fit
// at the minimum header width.
const MAX_HEADER_WIDTH: f32 = super::browser::DEFAULT_WIDTH;
const MIN_LANE_WIDTH: f32 = super::browser::MIN_WORKSPACE_WIDTH - TRACK_HEADER_WIDTH;
// Name and primary controls + separate 3px resize gutter and bottom border.
pub(super) const HEADER_ONLY_HEIGHT: f32 = super::track_header::NAME_HEIGHT + 4.0;

fn stepped_height(height: f32, maximum: f32) -> f32 {
    let max_steps = (maximum / HEADER_ONLY_HEIGHT).floor().max(1.0);
    (height / HEADER_ONLY_HEIGHT).round().clamp(1.0, max_steps) * HEADER_ONLY_HEIGHT
}

/// The pinned output row has layout identity without inventing a project TrackId.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Row {
    Track(TrackId),
    Main,
}
impl Row {
    fn track(self) -> Option<TrackId> {
        match self {
            Self::Track(id) => Some(id),
            Self::Main => None,
        }
    }
}

#[derive(Default)]
pub(super) struct TrackLayout {
    width: Option<f32>,
    pub(super) available_width: Option<f32>,
    heights: BTreeMap<Row, f32>,
    overview: Option<BTreeMap<Row, f32>>,
    drag: Option<ResizeDrag>,
    wheel_remainder: Option<(Row, f32)>,
    wheel_scroll_start: Option<gpui::ListOffset>,
    generation: u64,
    tracks: Vec<TrackId>,
    volume_lanes: std::collections::HashSet<TrackId>,
    proposals: ProposalRows,
    proposal_anchors: Vec<Anchor>,
    revision: Option<u64>,
    // Only an empty scene filter lacks a live top row to anchor the next layout.
    empty_focus_anchor: Option<(TrackId, gpui::Pixels)>,
    focus_ranges: std::rc::Rc<[(u64, u64)]>,
    pub(super) pending_reveal_track: Option<TrackId>,
}
/// View-only custody of row heights and a stable scroll anchor for Zoom Back.
/// The layout owner alone captures/restores these private maps; no musical or
/// native playback resources are retained.
pub(super) struct VerticalFitSnapshot {
    generation: u64,
    heights: BTreeMap<Row, f32>,
    overview: Option<BTreeMap<Row, f32>>,
    anchor: Option<TrackId>,
    scroll: gpui::ListOffset,
}

impl TrackLayout {
    fn active_heights(&self) -> &BTreeMap<Row, f32> {
        self.overview.as_ref().unwrap_or(&self.heights)
    }
    fn active_heights_mut(&mut self) -> &mut BTreeMap<Row, f32> {
        self.overview.as_mut().unwrap_or(&mut self.heights)
    }
}
/// Empty trailing track space as a fraction of the actual scroll viewport.
pub(super) const BOTTOM_SCROLL_SPACE_RATIO: f32 = 0.2;

struct ResizeDrag {
    track: Option<Row>,
    pointer: f32,
    original: f32,
    generation: u64,
    revision: u64,
    previous_width: Option<f32>,
    previous_heights: Option<BTreeMap<Row, f32>>,
    maximum: f32,
    moved: bool,
}

/// Keep pan/autoscroll's pixel interface while GPUI owns variable-row layout.
#[derive(Clone)]
pub(super) struct TrackScroll {
    pub(super) list: ListState,
}
impl TrackScroll {
    pub(super) fn new() -> Self {
        Self {
            list: ListState::new(0, gpui::ListAlignment::Top, px(100.0)).measure_all(),
        }
    }
    pub(super) fn offset(&self) -> gpui::Point<gpui::Pixels> {
        self.list.scroll_px_offset_for_scrollbar()
    }
    pub(super) fn max_offset(&self) -> gpui::Size<gpui::Pixels> {
        let native = self.list.max_offset_for_scrollbar();
        let Some(last) = self
            .list
            .item_count()
            .checked_sub(1)
            .and_then(|index| self.list.bounds_for_item(index))
        else {
            return native;
        };
        // GPUI's wheel/set-offset path includes padding but its maximum query
        // omits it. Use its measured final row and actual offset, not a second
        // track-height inventory, so pan/autoscroll share the wheel's endpoint.
        let viewport = self.list.viewport_bounds();
        let content_height = last.bottom() - viewport.top() - self.offset().y;
        let maximum = (content_height + viewport.size.height * BOTTOM_SCROLL_SPACE_RATIO
            - viewport.size.height)
            .max(px(0.));
        gpui::size(native.width, maximum)
    }
    pub(super) fn set_offset(&self, offset: gpui::Point<gpui::Pixels>) {
        self.list.set_offset_from_scrollbar(offset);
    }
    pub(super) fn scroll_to_item(&self, index: usize, strategy: gpui::ScrollStrategy) {
        if strategy == gpui::ScrollStrategy::Top {
            self.list.scroll_to(gpui::ListOffset {
                item_ix: index,
                offset_in_item: px(0.0),
            });
        } else {
            self.list.scroll_to_reveal_item(index);
        }
    }
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn logical_scroll_top_index(&self) -> usize {
        self.list.logical_scroll_top().item_ix
    }
    pub(super) fn remeasure(&self) {
        let top = self.list.logical_scroll_top();
        self.list.reset(self.list.item_count());
        self.list.scroll_to(top);
    }
    fn invalidate(&self, range: std::ops::Range<usize>, count: usize) {
        let top = self.list.logical_scroll_top();
        self.list.splice(range, count);
        self.list.scroll_to(top);
    }
}
/// A single canonical row move is a one-position rotation of the changed span.
/// Return the old source index and final insertion index, not an original gap.
fn single_row_move(old: &[TrackId], new: &[TrackId]) -> Option<(usize, usize)> {
    if old.len() != new.len() {
        return None;
    }
    let first = old.iter().zip(new).position(|(a, b)| a != b)?;
    let last = old.iter().zip(new).rposition(|(a, b)| a != b)?;
    if old[first] == new[last] && old[first + 1..=last] == new[first..last] {
        Some((first, last))
    } else if old[last] == new[first] && old[first..last] == new[first + 1..=last] {
        Some((last, first))
    } else {
        None
    }
}

/// Compute the minimal `ListOffset` adjustment needed to bring `target_row`
/// completely inside `[scroll_y, scroll_y + viewport_height]`.
/// Returns `None` when `target_row` is out of bounds or already fully visible.
pub(super) fn scroll_offset_to_reveal_row(
    row_heights: &[f32],
    current: gpui::ListOffset,
    viewport_height: f32,
    target_row: usize,
) -> Option<gpui::ListOffset> {
    if target_row >= row_heights.len() {
        return None;
    }
    let clean = |height: f32| {
        if height.is_finite() && height > 0.0 {
            height
        } else {
            0.0
        }
    };
    if !viewport_height.is_finite() || viewport_height <= 0.0 {
        return (current.item_ix != target_row || current.offset_in_item != px(0.0)).then_some(
            gpui::ListOffset {
                item_ix: target_row,
                offset_in_item: px(0.0),
            },
        );
    }
    let current_ix = current.item_ix.min(row_heights.len());
    let current_offset = clean(f32::from(current.offset_in_item));
    let scroll_y: f32 = row_heights[..current_ix]
        .iter()
        .map(|&h| clean(h))
        .sum::<f32>()
        + current_offset;
    let target_top: f32 = row_heights[..target_row].iter().map(|&h| clean(h)).sum();
    let target_height = clean(row_heights[target_row]);
    let target_bottom = target_top + target_height;
    if target_top < scroll_y {
        return Some(gpui::ListOffset {
            item_ix: target_row,
            offset_in_item: px(0.0),
        });
    }
    if target_bottom > scroll_y + viewport_height {
        if target_height >= viewport_height {
            return (current.item_ix != target_row || current.offset_in_item != px(0.0)).then_some(
                gpui::ListOffset {
                    item_ix: target_row,
                    offset_in_item: px(0.0),
                },
            );
        }
        let goal_y = (target_bottom - viewport_height).max(0.0);
        let mut y = 0.0;
        for (index, &raw_height) in row_heights[..target_row].iter().enumerate() {
            let height = clean(raw_height);
            if y + height > goal_y {
                return Some(gpui::ListOffset {
                    item_ix: index,
                    offset_in_item: px((goal_y - y).max(0.0)),
                });
            }
            y += height;
        }
        return Some(gpui::ListOffset {
            item_ix: target_row,
            offset_in_item: px(0.0),
        });
    }
    None
}

/// A contiguous insertion or removal preserves measurements on either side.
fn row_count_change(old: &[TrackId], new: &[TrackId]) -> Option<(std::ops::Range<usize>, usize)> {
    let start = old
        .iter()
        .zip(new)
        .take_while(|(old, new)| old == new)
        .count();
    if new.len() > old.len() {
        let inserted = new.len() - old.len();
        (old[start..] == new[start + inserted..]).then_some((start..start, inserted))
    } else if old.len() > new.len() {
        let removed = old.len() - new.len();
        let end = start + removed;
        (old[end..] == new[start..]).then_some((start..end, 0))
    } else {
        None
    }
}

impl EditorView {
    /// Arrangement-only A/Shift+A/H/Cmd+H/Q after child input. Text and capture retain ownership.
    /// `A` and `Shift+A` also work while focusing or dragging parameter controls and device cards.
    pub(super) fn arrangement_view_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        let toggle_overview = key == "h" && modifiers == Modifiers::secondary_key();
        let reveal_automation = key == "a"
            && modifiers
                == (Modifiers {
                    shift: true,
                    ..Modifiers::default()
                });
        let toggle_automation = key == "a"
            && modifiers == Modifiers::default()
            && !self.recording.computer_keyboard.enabled;
        let plain_layout = matches!(key, "h" | "q")
            && modifiers == Modifiers::default()
            && !self.recording.computer_keyboard.enabled;
        if event.is_held {
            return false;
        }
        if matches!(key, "h" | "0")
            && modifiers == Modifiers::default()
            && !self.recording.computer_keyboard.enabled
            && self.mode == super::EditorMode::Arrangement
            && self.tracks.automation_view.enabled
            && self.focus.is_focused(window)
            && self.arrangement_view_change_available(cx)
        {
            if key == "0" && self.has_automation_range() {
                return self.edit_automation_range(
                    super::device_automation::RangeEdit::Simplify,
                    window,
                    cx,
                );
            }
            if key == "h" && self.toggle_node_hold(cx) {
                return true;
            }
        }
        if toggle_automation || reveal_automation {
            if !self.automation_shortcut_focused(window, cx)
                || !self.automation_view_change_available(cx)
            {
                return false;
            }
            if reveal_automation {
                return self.reveal_arrangement_automation(cx);
            }
            return self.toggle_automation_view(cx);
        }
        if !(toggle_overview || plain_layout)
            || !(self.focus.is_focused(window)
                || self.track_header_focused(window)
                || self.section_focus_toggle_focused(window, cx))
            || !self.arrangement_navigation_available(cx)
        {
            return false;
        }
        if toggle_overview {
            self.tracks.layout.wheel_remainder = None;
            if self.tracks.layout.overview.take().is_none() {
                self.tracks.layout.overview = Some(BTreeMap::new());
            }
            self.tracks.scroll.remeasure();
            cx.notify();
            return true;
        }
        if key == "q" {
            self.toggle_arrangement_focus();
            cx.notify();
            return true;
        }
        self.tracks.layout.wheel_remainder = None;
        self.tracks
            .layout
            .heights
            .retain(|row, _| *row == Row::Main);
        self.tracks.layout.overview = None;
        self.tracks.scroll.remeasure();
        cx.notify();
        true
    }
    fn automation_shortcut_focused(&self, window: &Window, cx: &Context<Self>) -> bool {
        if self.midi_editor.focus.is_focused(window)
            || self.audio_detail.focus.is_focused(window)
            || window.context_stack().iter().any(|context| {
                context.contains("hex_text_editing")
                    || context.contains("hex_text_input")
                    || context.contains("hex_browser_search")
            })
        {
            return false;
        }
        self.focus.is_focused(window)
            || self.track_header_focused(window)
            || self.section_focus_toggle_focused(window, cx)
            || window.context_stack().iter().any(|context| {
                context.contains("hex_numeric_control")
                    || context.contains("hex_device_selection")
                    || context.contains("hex_response_graph_remove")
            })
    }
    /// Toggling or revealing Arrangement automation lanes is transient display
    /// state: permit it during live parameter adjustments while still blocking
    /// text entry, overlays, and held Arrangement/lane gestures.
    pub(super) fn automation_view_change_available(&self, cx: &Context<Self>) -> bool {
        self.mode == super::EditorMode::Arrangement
            && self.state.is_some()
            && !self.track_resize_active()
            && !self.track_reorder_active()
            && self.interaction.clip_name_edit.is_none()
            && !self.pending_clip_move_active()
            && !self.tracks.name.is_editing()
            && !self.timeline_nav.sections.naming()
            && !self.timeline_nav.sections.held()
            && !self.section_install_pending()
            && !self.has_blocking_overlay()
            && !self.project_tempo_editing(cx)
            && !self.gain_numeric_editing(cx)
            && !self.clip_numeric_editing(cx)
            && !self.device_panel.has_pending_text_edit(cx)
            && !self.tracks.gain_controls.has_pending_text_edit(cx)
            && !self.tracks.gain_lane.pointer_is_active()
            && !self.tracks.automation_view.devices.pointer_active()
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open
            && !self.persistence.project_open.busy()
            && self.persistence.pending_open_path.is_none()
            && !self.persistence.export_dialog_open
            && !self.persistence.save_dialog_open
            && !self.device_panel.preset_dialog_open
            && self.interaction.arrangement_pan.is_none()
            && self.interaction.pointer_down.is_none()
            && !self.device_panel.project_spectrum.resize_is_active()
            && !self.audio_detail.detail_resize.is_active()
            && !self.device_panel.navigation.is_active()
            && self.interaction.clip_paint_gesture.is_none()
            && self.interaction.active_clip_drag.is_none()
            && self.browser.active_audio_drag.is_none()
            && self.device_panel.active_native_drag.is_none()
            && self.interaction.active_trim_drag.is_none()
            && self.midi_editor.active_trim_drag.is_none()
            && self.interaction.active_fade_drag.is_none()
            && self.interaction.time_selection_gesture.is_none()
            && self.interaction.time_range_move_gesture.is_none()
            && self.interaction.loop_rail_gesture.is_none()
            && !self.locked_play_start_drag_active()
            && !self.scrub_active()
            && !cx.has_active_drag()
    }
    pub(super) fn arrangement_view_change_available(&self, cx: &Context<Self>) -> bool {
        !self.any_recording_blocks_edits() && self.arrangement_navigation_available(cx)
    }
    pub(super) fn arrangement_navigation_available(&self, cx: &Context<Self>) -> bool {
        self.arrangement_navigation_available_with_tempo(self.project_tempo_editing(cx), cx)
    }
    pub(super) fn arrangement_navigation_available_with_tempo(
        &self,
        tempo_editing: bool,
        cx: &Context<Self>,
    ) -> bool {
        self.mode == super::EditorMode::Arrangement
            && self.track_view_change_available_with_tempo(tempo_editing, cx)
    }
    pub(super) fn track_view_change_available(&self, cx: &Context<Self>) -> bool {
        self.track_view_change_available_with_tempo(self.project_tempo_editing(cx), cx)
    }
    fn track_view_change_available_with_tempo(
        &self,
        tempo_editing: bool,
        cx: &Context<Self>,
    ) -> bool {
        !(!self.track_layout_available()
            || self.tracks.name.is_editing()
            || self.timeline_nav.sections.naming()
            || self.timeline_nav.sections.held()
            || self.section_install_pending()
            || self.has_blocking_overlay()
            || tempo_editing
            || self.gain_numeric_editing(cx)
            || self.device_panel.sampler_parameter.numeric_draft_active()
            || self.tracks.gain_controls.has_pending_draft(cx)
            || super::device_panel::pending_send(self, cx).is_some()
            || self.tracks.gain_lane.pointer_is_active()
            || self.tracks.automation_view.devices.pointer_active()
            || self.clip_numeric_editing(cx)
            || self.persistence.project_open.busy()
            || self.persistence.pending_open_path.is_some()
            || self.persistence.export_dialog_open
            || self.persistence.save_dialog_open
            || self.device_panel.preset_dialog_open
            || self.interaction.arrangement_pan.is_some()
            || self.interaction.pointer_down.is_some()
            || self.device_panel.project_spectrum.resize_is_active()
            || self.audio_detail.detail_resize.is_active()
            || self.device_panel.navigation.is_active()
            || self.interaction.clip_paint_gesture.is_some()
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.time_range_move_gesture.is_some()
            || self.interaction.loop_rail_gesture.is_some()
            || self.locked_play_start_drag_active()
            || self.scrub_active()
            || cx.has_active_drag()
            || self.state.is_none())
    }
    fn maximum_header_width(&self) -> f32 {
        self.tracks
            .layout
            .available_width
            .map_or(MAX_HEADER_WIDTH, |width| {
                (width - self.timeline_leading_buffer_width() - MIN_LANE_WIDTH)
                    .clamp(TRACK_HEADER_WIDTH, MAX_HEADER_WIDTH)
            })
    }
    pub(super) fn capture_vertical_fit(&mut self) -> Option<VerticalFitSnapshot> {
        let state = self.state.clone()?;
        self.sync_track_layout(state.project.tracks());
        if self.tracks.layout.generation != self.project_generation
            || !self
                .timeline_caches
                .arrangement_bounds
                .is_some_and(|area| area.height.is_finite() && area.height > 0.0)
        {
            return None;
        }
        let scroll = self.tracks.scroll.list.logical_scroll_top();
        Some(VerticalFitSnapshot {
            generation: self.project_generation,
            heights: self.tracks.layout.heights.clone(),
            overview: self.tracks.layout.overview.clone(),
            anchor: self
                .arrangement_list_ordinal(scroll.item_ix)
                .and_then(|row| self.tracks.layout.tracks.get(row).copied()),
            scroll,
        })
    }

    /// Fit the inclusive visible row span, accounting for fixed automation lanes.
    /// Minimum operable row height wins when a large selection cannot fully fit.
    pub(super) fn fit_tracks_vertically(&mut self, members: &[TrackId]) -> bool {
        if self.track_resize_active()
            || self.tracks.layout.generation != self.project_generation
            || self.tracks.layout.revision != self.state.as_ref().map(|state| state.revision)
        {
            return false;
        }
        let Some(area) = self
            .timeline_caches
            .arrangement_bounds
            .filter(|area| area.height.is_finite() && area.height > 0.0)
        else {
            return false;
        };
        let mut rows = self
            .tracks
            .layout
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, id)| members.contains(id))
            .map(|(index, _)| index);
        let Some(first) = rows.next() else {
            return false;
        };
        let last = rows.next_back().unwrap_or(first);
        let tracks = &self.tracks.layout.tracks[first..=last];
        let first_row = self.arrangement_list_row(first);
        let last_row = self.arrangement_list_row(last);
        let proposal_height = self
            .arrangement_proposal_rows()
            .filter(|row| (first_row..last_row).contains(row))
            .count() as f32
            * TRACK_ROW_HEIGHT;
        let extra: f32 = tracks
            .iter()
            .map(|id| self.track_height(*id) - self.track_body_height(*id))
            .sum();
        let height = ((area.height - extra - proposal_height) / tracks.len() as f32)
            .clamp(HEADER_ONLY_HEIGHT, area.height.max(TRACK_ROW_HEIGHT));
        let scroll = self.tracks.scroll.list.logical_scroll_top();
        if tracks
            .iter()
            .all(|id| (self.track_body_height(*id) - height).abs() < 0.01)
            && scroll.item_ix == first_row
            && scroll.offset_in_item == px(0.0)
        {
            return false;
        }
        let layout = &mut self.tracks.layout;
        for id in &layout.tracks[first..=last] {
            layout
                .overview
                .as_mut()
                .unwrap_or(&mut layout.heights)
                .insert(Row::Track(*id), height);
        }
        self.tracks.scroll.remeasure();
        self.tracks
            .scroll
            .scroll_to_item(first_row, gpui::ScrollStrategy::Top);
        true
    }

    pub(super) fn restore_vertical_fit(&mut self, mut prior: VerticalFitSnapshot) {
        if prior.generation != self.project_generation {
            return;
        }
        let Some(state) = self.state.clone() else {
            return;
        };
        self.sync_track_layout(state.project.tracks());
        let maximum = self
            .timeline_caches
            .arrangement_bounds
            .filter(|area| area.height.is_finite())
            .map(|area| area.height.max(TRACK_ROW_HEIGHT));
        let retain = |row: &Row, height: &mut f32| match row {
            Row::Main => true,
            Row::Track(id) => {
                if let Some(maximum) = maximum {
                    *height = height.clamp(HEADER_ONLY_HEIGHT, maximum);
                }
                state.project.track(*id).is_some()
            }
        };
        prior.heights.retain(retain);
        if let Some(overview) = prior.overview.as_mut() {
            overview.retain(retain);
        }
        self.tracks.layout.heights = prior.heights;
        self.tracks.layout.overview = prior.overview;
        self.tracks.scroll.remeasure();
        let index = prior
            .anchor
            .and_then(|id| {
                self.tracks
                    .layout
                    .tracks
                    .iter()
                    .position(|item| *item == id)
            })
            .map(|ordinal| self.arrangement_list_row(ordinal))
            .unwrap_or(
                prior
                    .scroll
                    .item_ix
                    .min(self.tracks.scroll.list.item_count().saturating_sub(1)),
            );
        let height = self.arrangement_list_row_height(index).unwrap_or(0.0);
        self.tracks.scroll.list.scroll_to(gpui::ListOffset {
            item_ix: index,
            offset_in_item: if f32::from(prior.scroll.offset_in_item).is_finite() {
                prior.scroll.offset_in_item.clamp(px(0.0), px(height))
            } else {
                px(0.0)
            },
        });
    }

    pub(super) fn track_header_width(&self) -> f32 {
        self.tracks
            .layout
            .width
            .unwrap_or(DEFAULT_TRACK_HEADER_WIDTH)
            .clamp(TRACK_HEADER_WIDTH, self.maximum_header_width())
    }
    pub(super) fn track_resize_active(&self) -> bool {
        self.tracks.layout.drag.is_some()
    }
    /// True when a global header-width resize drag or a row-height drag on
    /// `track_id` specifically is active; avoids busting unrelated track headers.
    pub(super) fn track_resize_affects(&self, track_id: TrackId) -> bool {
        match self.tracks.layout.drag.as_ref() {
            None => false,
            Some(drag) => match drag.track {
                None => true, // global header width resize affects every header
                Some(row) => row.track() == Some(track_id),
            },
        }
    }
    /// Option-only wheel is local sizing; ordinary scrolling keeps its platform delta.
    pub(super) fn row_size_wheel(event: &ScrollWheelEvent) -> bool {
        event.modifiers.alt
            && !event.modifiers.shift
            && !event.modifiers.control
            && !event.modifiers.platform
            && !event.modifiers.function
    }

    pub(super) fn remember_row_size_scroll(&mut self) {
        self.tracks.layout.wheel_scroll_start = Some(self.tracks.scroll.list.logical_scroll_top());
    }

    /// Bubbling dispatch lets nested controls own their wheel input first. Main
    /// shares normal/overview maps; Returns deliberately retain their fixed size.
    pub(super) fn resize_row_wheel(
        &mut self,
        track: Option<TrackId>,
        event: &ScrollWheelEvent,
        cx: &mut Context<Self>,
    ) {
        if !Self::row_size_wheel(event)
            || !self.arrangement_navigation_available(cx)
            || !f32::from(event.position.x).is_finite()
            || !f32::from(event.position.y).is_finite()
            || track.is_some_and(|id| {
                self.state
                    .as_ref()
                    .is_none_or(|s| s.project.track(id).is_none())
            })
        {
            return;
        }
        if !matches!(event.touch_phase, gpui::TouchPhase::Moved) {
            self.tracks.layout.wheel_remainder = None;
        }
        // One physical wheel tick is one height step. Collect small trackpad
        // deltas on the hovered row before applying a step.
        const WHEEL_PIXELS_PER_STEP: f32 = 64.0;
        let delta = event.physical_wheel_ticks().map_or_else(
            || {
                f32::from(
                    event
                        .physical_delta()
                        .pixel_delta(px(WHEEL_PIXELS_PER_STEP))
                        .y,
                ) / WHEEL_PIXELS_PER_STEP
            },
            |ticks| ticks.y,
        );
        if !delta.is_finite() || delta == 0. {
            return;
        }
        cx.stop_propagation();
        // GPUI's list applies its native wheel delta before row listeners run.
        // Restore its captured position when sizing claims the input, including
        // sub-step deltas and events at a height limit.
        if let Some(scroll) = self.tracks.layout.wheel_scroll_start.take()
            && track.is_some()
        {
            self.tracks.scroll.list.scroll_to(scroll);
        }
        if event.is_momentum
            || matches!(
                event.touch_phase,
                gpui::TouchPhase::Ended | gpui::TouchPhase::Cancelled
            )
        {
            return;
        }
        let row = track.map_or(Row::Main, Row::Track);
        let remainder = self
            .tracks
            .layout
            .wheel_remainder
            .filter(|(owner, _)| *owner == row)
            .map_or(0.0, |(_, remainder)| remainder);
        let units = remainder + delta.clamp(-2.0, 2.0);
        let steps = units.trunc();
        self.tracks.layout.wheel_remainder = Some((row, units - steps));
        if steps == 0.0 {
            return;
        }
        let (original, maximum) = self.row_resize_geometry(row);
        let height = stepped_height(original + steps * HEADER_ONLY_HEIGHT, maximum);
        if (height - original) * steps <= 0.0 {
            return;
        }
        self.tracks.layout.active_heights_mut().insert(row, height);
        self.invalidate_track_size(track);
        if let Some(track) = track {
            self.keep_resized_track_top_in_view(track);
        }
        cx.notify();
    }

    // Keep the resized track's top anchored where it already is in view.
    // Leaving `logical_scroll_top` untouched preserves the exact viewport Y of
    // any track whose top is at or below the viewport top; if the track's top
    // was scrolled above the viewport top, bring it to the viewport top so it
    // stays visible and never scrolls off-screen when shrunk.
    fn keep_resized_track_top_in_view(&self, track: TrackId) {
        let Some(ordinal) = self.tracks.layout.tracks.iter().position(|id| *id == track) else {
            return;
        };
        let index = self.arrangement_list_row(ordinal);
        let scroll = self.tracks.scroll.list.logical_scroll_top();
        if scroll.item_ix > index || (scroll.item_ix == index && scroll.offset_in_item > px(0.0)) {
            self.tracks.scroll.list.scroll_to(gpui::ListOffset {
                item_ix: index,
                offset_in_item: px(0.0),
            });
        }
    }

    fn row_resize_geometry(&self, row: Row) -> (f32, f32) {
        let original = if row == Row::Main {
            // Flex may reduce Main after window resizing; its painted lane
            // excludes the one-pixel top border, just as edge resizing does.
            self.timeline_caches
                .main_track_lane_bounds
                .filter(|lane| {
                    self.timeline_caches.main_track_lane_epoch
                        == self.timeline_caches.drag_layout_generation
                        && lane.height.is_finite()
                        && lane.height > 0.
                })
                .map_or_else(|| self.main_track_height(), |lane| lane.height + 1.)
        } else {
            self.row_body_height(row)
        };
        let available = self
            .timeline_caches
            .arrangement_bounds
            .filter(|body| body.height.is_finite())
            .map_or(TRACK_ROW_HEIGHT, |body| body.height.max(TRACK_ROW_HEIGHT));
        (
            original,
            if row == Row::Main {
                available.max(original)
            } else {
                available
            },
        )
    }
}

#[cfg(test)]
mod scroll_reveal_tests {
    use super::scroll_offset_to_reveal_row;
    use gpui::{ListOffset, px};

    fn offset(item_ix: usize, offset_in_item: f32) -> ListOffset {
        ListOffset {
            item_ix,
            offset_in_item: px(offset_in_item),
        }
    }

    fn as_tuple(value: Option<ListOffset>) -> Option<(usize, f32)> {
        value.map(|offset| (offset.item_ix, f32::from(offset.offset_in_item)))
    }

    #[test]
    fn already_visible_row_does_not_scroll() {
        let heights = [64.0; 10];
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &heights,
                offset(2, 0.0),
                256.0,
                2
            )),
            None
        );
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &heights,
                offset(2, 0.0),
                256.0,
                5
            )),
            None
        );
    }

    #[test]
    fn row_above_or_partially_clipped_at_top_aligns_to_top() {
        let heights = [64.0; 10];
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &heights,
                offset(6, 0.0),
                256.0,
                5
            )),
            Some((5, 0.0))
        );
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &heights,
                offset(5, 12.0),
                256.0,
                5
            )),
            Some((5, 0.0))
        );
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &heights,
                offset(6, 20.0),
                256.0,
                2
            )),
            Some((2, 0.0))
        );
    }

    #[test]
    fn row_below_or_partially_clipped_at_bottom_scrolls_minimally() {
        let heights = [64.0; 12];
        // Viewport [0, 250]: row 3 spans [192, 256], clipped by 6px at bottom.
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &heights,
                offset(0, 0.0),
                250.0,
                3
            )),
            Some((0, 6.0))
        );
        // Viewport [0, 256]: row 9 spans [576, 640] -> goal_y = 384 -> item 6, offset 0.
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &heights,
                offset(0, 0.0),
                256.0,
                9
            )),
            Some((6, 0.0))
        );
        // Variable heights: [30, 90, 50, 80, 70], viewport 120, target 4 ([250, 320]) -> goal_y = 200 -> item 3, offset 30.
        let variable = [30.0, 90.0, 50.0, 80.0, 70.0];
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &variable,
                offset(0, 0.0),
                120.0,
                4
            )),
            Some((3, 30.0))
        );
    }

    #[test]
    fn tall_target_unknown_viewport_and_invalid_inputs_stay_bounded() {
        let heights = [64.0, 400.0, 64.0];
        // Target taller than viewport aligns its top to the viewport top.
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &heights,
                offset(0, 0.0),
                200.0,
                1
            )),
            Some((1, 0.0))
        );
        // Tall target already aligned to the viewport top does not scroll.
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &heights,
                offset(1, 0.0),
                200.0,
                1
            )),
            None
        );
        // Unknown/zero/NaN viewport falls back to top-aligning target.
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &heights,
                offset(0, 0.0),
                0.0,
                2
            )),
            Some((2, 0.0))
        );
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &heights,
                offset(0, 0.0),
                f32::NAN,
                2
            )),
            Some((2, 0.0))
        );
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &heights,
                offset(2, 0.0),
                0.0,
                2
            )),
            None
        );
        // Out-of-bounds target is a no-op.
        assert_eq!(
            as_tuple(scroll_offset_to_reveal_row(
                &heights,
                offset(0, 0.0),
                200.0,
                3
            )),
            None
        );
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use crate::editor::device_automation::host_tests::{
        CMD, Slot, TestWave, dotted_lane_point, header_assign, lane_points, lane_value_point, pump,
        window_with_gain,
    };
    use gpui::{Modifiers, MouseButton, TestAppContext, px, size};
    use hex_lattice_contract::DeviceAutomationTarget;

    #[gpui::test]
    fn held_gain_point_prevents_new_sampler_text_draft(cx: &mut TestAppContext) {
        let source = TestWave::new();
        let (mut visual, editor, _, track, _) =
            window_with_gain(cx, "hex.utility", Slot::Track, true, Some(&source.0));
        let sampler = editor.read_with(&visual, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .instrument()
                .unwrap()
                .id()
        });
        visual.simulate_resize(size(px(1600.0), px(800.0)));
        visual.run_until_parked();
        let toggle = visual
            .debug_bounds("automation-view-toggle")
            .unwrap()
            .center();
        visual.simulate_click(toggle, gpui::Modifiers::default());
        editor.update(&mut visual, |view, cx| {
            view.tracks.gain_lane.track = Some(track);
            cx.notify();
        });
        visual.run_until_parked();
        let sampler_selector =
            Box::leak(format!("sampler-attack-{}-value", sampler.value()).into_boxed_str());
        let sampler_at = visual.debug_bounds(sampler_selector).unwrap().center();
        let beat = editor.read_with(&visual, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .gain_envelope()[0]
                .beat
        });
        let marker =
            Box::leak(format!("gain-point-{}-{}", track.value(), beat.raw()).into_boxed_str());
        let at = visual
            .debug_bounds(marker)
            .expect("authored gain point")
            .center();
        let prior = editor.read_with(&visual, |view, _| view.state.as_ref().unwrap().clone());
        visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        editor.read_with(&visual, |view, _| {
            assert!(view.tracks.gain_lane.draft.is_some())
        });
        visual.simulate_click(sampler_at, Modifiers::default());
        editor.read_with(&visual, |view, _| {
            assert!(view.tracks.gain_lane.pending.is_some())
        });
        visual.simulate_keystrokes("secondary-a");
        visual.simulate_input("invalid");
        editor.read_with(&visual, |view, _| {
            assert!(
                !view.device_panel.sampler_parameter.numeric_draft_active(),
                "sampler draft began while gain point was held"
            );
        });
        visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        pump(&mut visual, &editor);
        editor.read_with(&visual, |view, _| {
            assert!(view.tracks.gain_lane.pending.is_none());
            let current = view.state.as_ref().unwrap();
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_eq!(current.revision, prior.revision + 1);
            assert_eq!(
                current.project.track(track).unwrap().gain_envelope(),
                prior.project.track(track).unwrap().gain_envelope()
            );
        });
        visual.run_until_parked();
        visual.simulate_click(sampler_at, Modifiers::default());
        visual.simulate_keystrokes("secondary-a");
        visual.simulate_input("invalid");
        editor.read_with(&visual, |view, _| {
            assert!(view.device_panel.sampler_parameter.numeric_draft_active())
        });
    }

    #[gpui::test]
    fn invalid_sampler_text_blocks_starting_an_automation_gesture(cx: &mut TestAppContext) {
        let source = TestWave::new();
        let (mut visual, editor, owner, track, device) =
            window_with_gain(cx, "hex.utility", Slot::Track, false, Some(&source.0));
        let sampler = editor.read_with(&visual, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .instrument()
                .unwrap()
                .id()
        });
        let target =
            DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1));
        header_assign(&mut visual, &editor, owner, target);
        visual.simulate_resize(size(px(1600.0), px(800.0)));
        visual.run_until_parked();
        let selector =
            Box::leak(format!("sampler-attack-{}-value", sampler.value()).into_boxed_str());
        let position = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_click(position, Modifiers::default());
        visual.simulate_keystrokes("secondary-a");
        visual.simulate_input("invalid");
        editor.read_with(&visual, |view, _| {
            assert!(
                view.device_panel.sampler_parameter.numeric_draft_active(),
                "sampler text must be active before the automation press"
            )
        });
        let at = dotted_lane_point(&mut visual, device, target, 0.6);
        editor.read_with(&visual, |view, _| {
            assert!(
                view.device_panel.sampler_parameter.numeric_draft_active(),
                "sampler text must survive a repaint"
            )
        });
        visual.simulate_mouse_down(at, MouseButton::Left, CMD);
        editor.read_with(&visual, |view, cx| {
            assert!(view.device_panel.sampler_parameter.numeric_draft_active());
            assert_eq!(
                crate::editor::sampler_parameter::tests::sampler_text(view, cx),
                "invalid"
            );
            assert!(!view.tracks.automation_view.devices.point_draft_active());
        });
        visual.simulate_mouse_up(at, MouseButton::Left, CMD);
        editor.update(&mut visual, |view, cx| {
            assert!(view.cancel_sampler_drafts(cx));
        });
        visual.simulate_mouse_down(at, MouseButton::Left, CMD);
        visual.simulate_mouse_up(at, MouseButton::Left, CMD);
        visual.run_until_parked();
        pump(&mut visual, &editor);
        assert_eq!(lane_points(&visual, &editor, device, target).len(), 1);

        // The reverse order must also preserve the first draft. A press over
        // the sampler while automation owns the pointer cannot start text.
        let first_value = lane_points(&visual, &editor, device, target)[0].value.get();
        let next = lane_value_point(&mut visual, &editor, device, target, 0.3, first_value);
        let sampler_at = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_mouse_down(next, MouseButton::Left, CMD);
        editor.read_with(&visual, |view, _| {
            assert!(view.tracks.automation_view.devices.point_draft_active());
        });
        visual.simulate_mouse_down(sampler_at, MouseButton::Left, Modifiers::default());
        editor.read_with(&visual, |view, _| {
            assert!(view.tracks.automation_view.devices.point_draft_active());
            assert!(!view.device_panel.sampler_parameter.numeric_draft_active());
        });
        visual.simulate_mouse_up(next, MouseButton::Left, CMD);
        pump(&mut visual, &editor);
        assert_eq!(lane_points(&visual, &editor, device, target).len(), 2);
    }
}
