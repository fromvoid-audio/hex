//! Visual Arrangement track marks (`'` tap/hold picker modal, hold-`'` hover/click
//! deletion, color-coded lane overlays with labels, live playhead/play-mark
//! track-header spotlighting, and toolbar visibility toggle).
mod menu;

use super::{EditorMode, EditorView, ViewState, transport::MiniTooltip, viewport::Viewport};
use crate::theme;
use gpui::{
    AnyElement, Context, Div, Entity, Hsla, KeyDownEvent, KeyUpEvent, Pixels, Point, Subscription,
    Window, div, prelude::*, px, relative, rgb,
};
use hex_project::{
    BeatTime, Command, ElementColor, FocalMarkTarget, FocalRange, MarkType, MarkTypeId, Track,
    TrackId,
};
use hex_session::service::Request;
use hex_widgets::{TextInput, Toggle, ToggleAppearance, ToggleChanged, ToggleConfig};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FocalKeyState {
    #[default]
    Up,
    Held,
    Used,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FocalRangeTarget {
    pub(super) track: TrackId,
    pub(super) range: FocalRange,
}

#[derive(Clone, Debug)]
pub(super) struct MarkMenuEntry {
    pub(super) target: FocalMarkTarget,
    pub(super) name: String,
    pub(super) color: ElementColor,
}

pub(super) enum MarkTypeInlineEdit {
    Add {
        color: ElementColor,
        input: Entity<TextInput>,
    },
    Rename {
        mark_type: MarkTypeId,
        color: ElementColor,
        input: Entity<TextInput>,
    },
}

pub(super) enum PendingStarterAction {
    Edit(usize),
    Delete(usize),
    Add { name: String, color: ElementColor },
}

pub(super) struct FocalMarkMenu {
    pub(super) anchor: Point<Pixels>,
    pub(super) highlighted: usize,
    pub(super) pinned: bool,
    pub(super) editing: Option<MarkTypeInlineEdit>,
}

struct SubmittedFocalDeletes {
    generation: u64,
    revision: u64,
    targets: BTreeSet<(TrackId, u64, u64)>,
}

pub(super) struct FocalDeleteState {
    pub(super) show_marks: bool,
    marks_toggle: Option<Entity<Toggle>>,
    marks_toggle_subscription: Option<Subscription>,
    pub(super) active_mark_type: Option<MarkTypeId>,
    pub(super) pending_active_starter: Option<usize>,
    pub(super) pending_starter_action: Option<PendingStarterAction>,
    pub(super) key: FocalKeyState,
    pub(super) menu: Option<FocalMarkMenu>,
    pub(super) hovered: Option<FocalRangeTarget>,
    consumed_mouse_down: bool,
    /// Prevent double-deleting the same mark range on rapid clicks before the
    /// worker publishes the next revision.
    submitted: Option<SubmittedFocalDeletes>,
}

impl Default for FocalDeleteState {
    fn default() -> Self {
        Self {
            show_marks: true,
            marks_toggle: None,
            marks_toggle_subscription: None,
            active_mark_type: None,
            pending_active_starter: None,
            pending_starter_action: None,
            key: FocalKeyState::Up,
            menu: None,
            hovered: None,
            consumed_mouse_down: false,
            submitted: None,
        }
    }
}

impl FocalDeleteState {
    pub(super) fn is_active(&self) -> bool {
        self.key != FocalKeyState::Up
    }

    pub(super) fn is_menu_open(&self) -> bool {
        self.menu.is_some()
    }

    pub(super) fn is_pinned(&self) -> bool {
        self.menu.as_ref().is_some_and(|menu| menu.pinned)
    }

    pub(super) fn is_editing(&self) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|menu| menu.editing.is_some())
    }
}

pub(super) fn focal_color() -> u32 {
    theme::color(theme::PaletteRole::Secondary)
}

pub(super) fn mark_type_accent(project: &hex_project::Project, mark_type: MarkTypeId) -> u32 {
    project
        .mark_type(mark_type)
        .map_or_else(focal_color, |mt| theme::element_colors(mt.color()).accent)
}

pub(super) fn focal_hover_color(accent: u32) -> u32 {
    let blend = |shift: u32| {
        let channel = ((accent >> shift) & 0xff) as f32;
        (channel + (255.0 - channel) * 0.45)
            .round()
            .clamp(0.0, 255.0) as u32
    };
    (blend(16) << 16) | (blend(8) << 8) | blend(0)
}

/// Build the visual track-header highlight overlay for a currently marked track.
/// Used identically by both the 60 Hz sibling `FocalHeadersView` and inline fallback.
pub(super) fn build_header_focal_overlay(track_id: TrackId, accent: u32) -> gpui::Div {
    div()
        .debug_selector(move || format!("focal-track-header-{}", track_id.value()))
        .size_full()
        .relative()
        .overflow_hidden()
        .bg(Hsla::from(rgb(accent)).alpha(0.20))
        // Crisp 3px left glowing rail.
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px(3.0))
                .bg(rgb(accent)),
        )
        // Top & bottom accent rules so marked headers pop in tall mixes.
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(1.5))
                .bg(Hsla::from(rgb(accent)).alpha(0.85)),
        )
        .child(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(px(1.5))
                .bg(Hsla::from(rgb(accent)).alpha(0.85)),
        )
}

impl EditorView {
    /// Toolbar toggle button to show or hide all visual track marks (lane
    /// overlays and track-header spotlights) without mutating project state.
    pub(super) fn track_marks_toggle(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        if self.focal_delete.marks_toggle.is_none() {
            let Ok(config) = ToggleConfig::new(
                "track-marks-toggle",
                theme::text("'"),
                self.focal_delete.show_marks,
                theme::control_style(),
            ) else {
                return div().id("track-marks-control");
            };
            let toggle = cx.new(|cx| {
                Toggle::from_config(cx, config.with_appearance(ToggleAppearance::CompactButton))
            });
            toggle.update(cx, |toggle, cx| toggle.set_tab_navigation(true, cx));
            let sub = cx.subscribe(&toggle, |view, _, event: &ToggleChanged, cx| {
                if view.focal_delete.show_marks != event.checked {
                    view.set_track_marks_visible(event.checked, cx);
                }
            });
            self.focal_delete.marks_toggle = Some(toggle);
            self.focal_delete.marks_toggle_subscription = Some(sub);
        }
        if let Some(toggle) = &self.focal_delete.marks_toggle {
            toggle.update(cx, |toggle, cx| {
                toggle.set_checked(self.focal_delete.show_marks, cx);
                let _ = toggle.set_external_style(theme::control_style(), cx);
            });
        }
        let tooltip_label = if self.focal_delete.show_marks {
            "hide track marks · '"
        } else {
            "show track marks · '"
        };
        div()
            .id("track-marks-control")
            .debug_selector(|| "track-marks-control".into())
            .flex()
            .items_center()
            .w(px(20.0))
            .h(px(20.0))
            .flex_shrink_0()
            .children(self.focal_delete.marks_toggle.clone())
            .tooltip(move |_, cx| {
                cx.new(|_| MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text(tooltip_label),
                })
                .into()
            })
            .on_click(|_, _, cx| cx.stop_propagation())
    }

    pub(super) fn set_track_marks_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.focal_delete.show_marks == visible {
            return;
        }
        self.focal_delete.show_marks = visible;
        if !visible {
            self.focal_delete.hovered = None;
        }
        let active = self.active_focal_tracks();
        let focal_entity = self.playback_subviews.focal_headers.clone();
        focal_entity.update(cx, |view, cx| {
            if view.sync(active) {
                cx.notify();
            }
        });
        cx.notify();
    }

    /// Reference timeline frame used to highlight marked track headers:
    /// the live playhead while playing, or the active play mark / cursor while stopped.
    pub(super) fn focal_reference_frame(&self) -> Option<u64> {
        self.state.as_ref()?;
        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(Ordering::Acquire));
        if playing {
            return Some(self.audible_cursor_position());
        }
        let has_play_mark = self.interaction.play_start_at_beginning
            || self.valid_locked_play_start().is_some()
            || self.normalized_time_selection().is_some()
            || self
                .interaction
                .edit_cursor
                .is_some_and(|cursor| cursor.generation == self.project_generation);
        if has_play_mark {
            Some(self.playback_start_frame())
        } else {
            Some(self.audible_cursor_position())
        }
    }

    /// Active marked tracks and their resolved RGB accent colors at
    /// [`Self::focal_reference_frame`]. Empty when track marks are hidden.
    pub(super) fn active_focal_tracks(&self) -> BTreeMap<TrackId, u32> {
        if !self.focal_delete.show_marks {
            return BTreeMap::new();
        }
        let Some(state) = self.state.as_ref() else {
            return BTreeMap::new();
        };
        let Some(frame) = self.focal_reference_frame() else {
            return BTreeMap::new();
        };
        let Ok(beat) = state.project.tempo_map().frame_to_beat(frame) else {
            return BTreeMap::new();
        };
        state
            .project
            .tracks()
            .iter()
            .filter_map(|track| {
                let mark_type = track.focal_mark_at(beat)?;
                Some((track.id(), mark_type_accent(&state.project, mark_type)))
            })
            .collect()
    }

    pub(super) fn current_track_focal_color(&self, track_id: TrackId) -> Option<u32> {
        if !self.focal_delete.show_marks {
            return None;
        }
        let state = self.state.as_ref()?;
        let track = state.project.track(track_id)?;
        if track.focal_ranges().is_empty() {
            return None;
        }
        let frame = self.focal_reference_frame()?;
        let beat = state.project.tempo_map().frame_to_beat(frame).ok()?;
        let mark_type = track.focal_mark_at(beat)?;
        Some(mark_type_accent(&state.project, mark_type))
    }

    /// Resolve the target `(tracks, start, end)` for pressing `'` in Arrangement view.
    fn focal_toggle_target(&self) -> Option<(Vec<TrackId>, BeatTime, BeatTime)> {
        let state = self.state.as_ref()?;
        let tempo = state.project.tempo_map();

        // 1. Explicit Arrangement time selection (covers clips and/or empty lane time).
        if let Some(range) = self.normalized_time_selection()
            && !range.tracks().is_empty()
            && let Ok(start) = tempo.frame_to_beat(range.start())
            && let Ok(end) = tempo.frame_to_beat(range.end())
            && start < end
        {
            return Some((range.tracks().to_vec(), start, end));
        }

        // 2. Selected Arrangement clip(s): union their tracks and bounding beat span.
        let selected_clips = self.selected_clip_ids();
        if !selected_clips.is_empty() {
            let mut tracks = Vec::new();
            let mut min_start: Option<BeatTime> = None;
            let mut max_end: Option<BeatTime> = None;
            for track in state.project.tracks() {
                let mut track_hit = false;
                for clip in track.clips() {
                    if selected_clips.contains(&clip.id())
                        && let Some(end_frame) = clip.start().checked_add(clip.duration())
                        && let Ok(start) = tempo.frame_to_beat(clip.start())
                        && let Ok(end) = tempo.frame_to_beat(end_frame)
                        && start < end
                    {
                        track_hit = true;
                        min_start = Some(min_start.map_or(start, |old| old.min(start)));
                        max_end = Some(max_end.map_or(end, |old| old.max(end)));
                    }
                }
                for clip in track.midi_clips() {
                    if selected_clips.contains(&clip.id())
                        && let Some(end_raw) = clip.start().raw().checked_add(clip.length().raw())
                    {
                        let start = clip.start();
                        let end = BeatTime::from_raw(end_raw);
                        if start < end {
                            track_hit = true;
                            min_start = Some(min_start.map_or(start, |old| old.min(start)));
                            max_end = Some(max_end.map_or(end, |old| old.max(end)));
                        }
                    }
                }
                if track_hit {
                    tracks.push(track.id());
                }
            }
            if let (Some(start), Some(end)) = (min_start, max_end)
                && !tracks.is_empty()
                && start < end
            {
                return Some((tracks, start, end));
            }
        }

        // 3. Single selected Arrangement section + selected track(s).
        if self.sections.selected_ids().len() <= 1
            && let Some(section_id) = self.sections.selected
            && let Some(section) = state.project.arrangement_section(section_id)
        {
            let mut tracks: Vec<TrackId> = state
                .project
                .tracks()
                .iter()
                .filter(|track| self.track_selection.contains(track.id()))
                .map(Track::id)
                .collect();
            if tracks.is_empty()
                && let Some(selected) = self.selected_track()
                && state.project.track(selected).is_some()
            {
                tracks.push(selected);
            }
            if !tracks.is_empty() {
                return Some((tracks, section.start(), section.end()));
            }
        }

        None
    }

    fn default_focal_mark_target(&self) -> FocalMarkTarget {
        if let Some(state) = self.state.as_ref() {
            if let Some(active) = self.focal_delete.active_mark_type
                && state.project.mark_type(active).is_some()
            {
                return FocalMarkTarget::Existing(active);
            }
            if let Some(first) = state.project.mark_types().first() {
                return FocalMarkTarget::Existing(first.id());
            }
        }
        FocalMarkTarget::Starter(0)
    }

    /// Toggle track marking on the current Arrangement selection (`'`) using the active mark type.
    pub(super) fn toggle_focal_point(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let target = self.default_focal_mark_target();
        self.toggle_focal_point_with(target, window, cx)
    }

    pub(super) fn toggle_focal_point_with(
        &mut self,
        mark_type: FocalMarkTarget,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.mode != EditorMode::Arrangement
            || self.has_blocking_overlay()
            || self.midi_editor.focus.is_focused(window)
            || self.audio_detail.focus.is_focused(window)
        {
            return false;
        }
        let Some((tracks, start, end)) = self.focal_toggle_target() else {
            self.status = "select a time range or clip, then press ' to mark".into();
            return false;
        };
        match mark_type {
            FocalMarkTarget::Existing(id) => {
                self.focal_delete.active_mark_type = Some(id);
                self.focal_delete.pending_active_starter = None;
            }
            FocalMarkTarget::Starter(index) => {
                self.focal_delete.pending_active_starter = Some(index);
            }
        }
        if !self.focal_delete.show_marks {
            self.set_track_marks_visible(true, cx);
        }
        self.enqueue(Request::Edit(Command::ToggleTrackFocalRange {
            tracks,
            start,
            end,
            mark_type,
        }))
    }

    pub(super) fn is_focal_delete_mode(&self) -> bool {
        self.focal_delete.key != FocalKeyState::Up
            && !self.focal_delete.is_pinned()
            && self.mode == EditorMode::Arrangement
            && !self.has_blocking_overlay()
    }

    fn focal_key_context_valid(&self, window: &Window, cx: &Context<Self>) -> bool {
        if self.mode != EditorMode::Arrangement
            || self.has_blocking_overlay()
            || self.midi_editor.focus.is_focused(window)
            || self.audio_detail.focus.is_focused(window)
            || self.gain_numeric_editing(cx)
            || self.interaction.active_clip_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.clip_paint_gesture.is_some()
            || self.sections.held()
        {
            return false;
        }
        let context = window.context_stack();
        context.iter().any(|key| key.contains("hex_editor"))
            && !context.iter().any(|key| {
                key.contains("hex_text_editing")
                    || key.contains("hex_text_input")
                    || key.contains("hex_browser_search")
                    || key.contains("hex_midi")
                    || key.contains("hex_audio_events")
                    || key.contains("hex_device_selection")
            })
    }

    /// Handle `'` press-and-hold dropdown selection, arrow navigation, inline
    /// mark-type editor commit/cancel, and Escape cancellation.
    pub(super) fn focal_delete_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.focal_delete.is_editing() {
            if event.keystroke.modifiers == gpui::Modifiers::default() {
                if event.keystroke.key == "enter" {
                    self.commit_mark_type_edit(window, cx);
                    return true;
                }
                if event.keystroke.key == "escape" {
                    self.cancel_mark_type_edit(window, cx);
                    return true;
                }
            }
            return false;
        }

        if self.focal_delete.is_active() || self.focal_delete.is_menu_open() {
            if event.keystroke.key == "escape" {
                self.cancel_focal_delete();
                self.focus.focus(window);
                return true;
            }
            if event.keystroke.modifiers == gpui::Modifiers::default()
                && self.focal_delete.is_menu_open()
            {
                if event.keystroke.key == "up" {
                    return self.step_mark_menu_highlight(-1);
                }
                if event.keystroke.key == "down" {
                    return self.step_mark_menu_highlight(1);
                }
                if event.keystroke.key == "enter" && self.focal_delete.is_pinned() {
                    if let Some(index) = self.focal_delete.menu.as_ref().map(|m| m.highlighted) {
                        self.apply_mark_menu_index(index, window, cx);
                    }
                    return true;
                }
            }
        }

        if event.keystroke.key != "'" || event.keystroke.modifiers != gpui::Modifiers::default() {
            return false;
        }
        if self.focal_delete.key != FocalKeyState::Up {
            // Keep menu open across OS key-repeat while holding `'`.
            return true;
        }
        if self.focal_delete.is_pinned() {
            self.cancel_focal_delete();
            return true;
        }
        if event.is_held || !self.focal_key_context_valid(window, cx) {
            return false;
        }

        let items = self.mark_menu_items();
        let highlighted = self.active_mark_menu_index(&items);
        let mouse = window.mouse_position();
        self.focal_delete.key = FocalKeyState::Held;
        self.focal_delete.menu = Some(FocalMarkMenu {
            anchor: mouse,
            highlighted,
            pinned: false,
            editing: None,
        });
        self.focal_delete.hovered = if self.focal_delete.show_marks {
            self.hit_test_focal_range(f32::from(mouse.x), f32::from(mouse.y))
        } else {
            None
        };
        true
    }

    pub(super) fn focal_delete_key_up(
        &mut self,
        event: &KeyUpEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key != "'" {
            return false;
        }
        if self.focal_delete.is_pinned() {
            self.focal_delete.key = FocalKeyState::Up;
            self.focal_delete.hovered = None;
            return true;
        }
        let prior = std::mem::take(&mut self.focal_delete.key);
        let menu = self.focal_delete.menu.take();
        self.focal_delete.hovered = None;
        self.focal_delete.submitted = None;
        if prior == FocalKeyState::Held && self.mode == EditorMode::Arrangement {
            let items = self.mark_menu_items();
            let target = menu
                .and_then(|m| items.get(m.highlighted).map(|entry| entry.target))
                .unwrap_or_else(|| self.default_focal_mark_target());
            self.toggle_focal_point_with(target, window, cx);
        }
        matches!(prior, FocalKeyState::Held | FocalKeyState::Used)
    }

    pub(super) fn cancel_focal_delete(&mut self) -> bool {
        let changed = self.focal_delete.key != FocalKeyState::Up
            || self.focal_delete.menu.is_some()
            || self.focal_delete.hovered.is_some()
            || self.focal_delete.consumed_mouse_down
            || self.focal_delete.submitted.is_some()
            || self.focal_delete.pending_starter_action.is_some();
        self.focal_delete.key = FocalKeyState::Up;
        self.focal_delete.menu = None;
        self.focal_delete.hovered = None;
        self.focal_delete.consumed_mouse_down = false;
        self.focal_delete.submitted = None;
        self.focal_delete.pending_starter_action = None;
        changed
    }

    pub(super) fn clear_focal_delete_submitted(&mut self) {
        self.focal_delete.submitted = None;
    }

    fn focal_range_already_submitted(
        &self,
        revision: u64,
        track: TrackId,
        range: FocalRange,
    ) -> bool {
        self.focal_delete.submitted.as_ref().is_some_and(|batch| {
            batch.generation == self.project_generation
                && batch.revision == revision
                && batch
                    .targets
                    .contains(&(track, range.start().raw(), range.end().raw()))
        })
    }

    /// Hit-test visible Arrangement mark ranges at window pointer `(x, y)`
    /// using the exact lane and viewport geometry rendered by [`Self::focal_lane_overlays`].
    pub(super) fn hit_test_focal_range(&self, x: f32, y: f32) -> Option<FocalRangeTarget> {
        if !self.focal_delete.show_marks
            || self.mode != EditorMode::Arrangement
            || self.has_blocking_overlay()
            || self.context_menu.is_some()
            || self.settings.theme.open
            || self.settings.tuning.open
            || super::device_panel::picker_is_open(self)
        {
            return None;
        }
        let state = self.state.as_ref()?;
        let viewport = self.visible_viewport(state.timeline_frames);
        let viewport_end = viewport.start.checked_add(viewport.length)?;
        if viewport.length == 0 {
            return None;
        }
        let (track_id, lane) = self.visible_lane_at(x, y)?;
        if lane.width <= 0.0 || lane.height <= 0.0 {
            return None;
        }
        let track = state.project.track(track_id)?;
        let tempo = state.project.tempo_map();
        for &range in track.focal_ranges() {
            if self.focal_range_already_submitted(state.revision, track_id, range) {
                continue;
            }
            let Ok(start_frame) = tempo.beat_to_frame(range.start()) else {
                continue;
            };
            let Ok(end_frame) = tempo.beat_to_frame(range.end()) else {
                continue;
            };
            let visible_start = start_frame.max(viewport.start);
            let visible_end = end_frame.min(viewport_end);
            if visible_start >= visible_end {
                continue;
            }
            let left_frac = (visible_start - viewport.start) as f32 / viewport.length as f32;
            let width_frac = (visible_end - visible_start) as f32 / viewport.length as f32;
            let left_px = lane.left + left_frac * lane.width;
            let right_px = (left_px + width_frac * lane.width).max(left_px + 2.0);
            if x >= left_px && x <= right_px {
                return Some(FocalRangeTarget {
                    track: track_id,
                    range,
                });
            }
        }
        None
    }

    pub(super) fn update_focal_delete_hover(&mut self, x: f32, y: f32) -> bool {
        let next = if self.is_focal_delete_mode() {
            self.hit_test_focal_range(x, y)
        } else {
            None
        };
        if self.focal_delete.hovered != next {
            self.focal_delete.hovered = next;
            true
        } else {
            false
        }
    }

    pub(super) fn delete_focal_range_at(&mut self, x: f32, y: f32) -> bool {
        if !self.is_focal_delete_mode() {
            return false;
        }
        let Some(target) = self.hit_test_focal_range(x, y) else {
            return false;
        };
        let Some(revision) = self.state.as_ref().map(|state| state.revision) else {
            return false;
        };
        self.focal_delete.key = FocalKeyState::Used;
        self.focal_delete.menu = None;
        self.focal_delete.consumed_mouse_down = true;
        self.interaction.suppress_cursor_click = true;
        let key = (
            target.track,
            target.range.start().raw(),
            target.range.end().raw(),
        );
        let already_submitted =
            self.focal_range_already_submitted(revision, target.track, target.range);
        if !already_submitted
            && self.enqueue(Request::Edit(Command::RemoveTrackFocalRange {
                track: target.track,
                start: target.range.start(),
                end: target.range.end(),
            }))
        {
            match &mut self.focal_delete.submitted {
                Some(batch)
                    if batch.generation == self.project_generation
                        && batch.revision == revision =>
                {
                    batch.targets.insert(key);
                }
                slot => {
                    let mut targets = BTreeSet::new();
                    targets.insert(key);
                    *slot = Some(SubmittedFocalDeletes {
                        generation: self.project_generation,
                        revision,
                        targets,
                    });
                }
            }
        }
        self.focal_delete.hovered = None;
        true
    }

    pub(super) fn finish_focal_delete_mouse_up(&mut self) -> bool {
        std::mem::take(&mut self.focal_delete.consumed_mouse_down)
    }

    /// Lane overlays highlighting every visible mark range on `track` in its
    /// mark type's color, covering both clips and empty lane time. Lights up on
    /// hover while holding `'`. Empty when track marks are hidden via toolbar toggle.
    pub(super) fn focal_lane_overlays(
        &self,
        state: &ViewState,
        track: &Track,
        viewport: Viewport,
        scale_factor: f32,
    ) -> Vec<AnyElement> {
        if !self.focal_delete.show_marks {
            return Vec::new();
        }
        let ranges = track.focal_ranges();
        if ranges.is_empty() || viewport.length == 0 {
            return Vec::new();
        }
        let Some(viewport_end) = viewport.start.checked_add(viewport.length) else {
            return Vec::new();
        };
        let tempo = state.project.tempo_map();
        let delete_mode = self.is_focal_delete_mode();
        let hovered_range = if delete_mode {
            self.focal_delete
                .hovered
                .filter(|target| target.track == track.id())
                .map(|target| target.range)
        } else {
            None
        };
        let track_id = track.id();
        let hairline = 1.0 / scale_factor.max(1.0);
        let label_bg = theme::color(theme::PaletteRole::Background);

        let mut overlays = Vec::new();
        for (index, &range) in ranges.iter().enumerate() {
            let Ok(start_frame) = tempo.beat_to_frame(range.start()) else {
                continue;
            };
            let Ok(end_frame) = tempo.beat_to_frame(range.end()) else {
                continue;
            };
            let visible_start = start_frame.max(viewport.start);
            let visible_end = end_frame.min(viewport_end);
            if visible_start >= visible_end {
                continue;
            }
            let left_frac = (visible_start - viewport.start) as f32 / viewport.length as f32;
            let width_frac = (visible_end - visible_start) as f32 / viewport.length as f32;
            let show_left_edge = start_frame >= viewport.start;
            let show_right_edge = end_frame <= viewport_end;
            let mark_type = state.project.mark_type(range.mark_type());
            let accent =
                mark_type.map_or_else(focal_color, |mt| theme::element_colors(mt.color()).accent);
            let hover_accent = focal_hover_color(accent);
            let is_hovered = hovered_range == Some(range);
            let line_color = if is_hovered { hover_accent } else { accent };
            let wash_alpha = if is_hovered { 0.38 } else { 0.18 };
            let top_bar_height = if is_hovered { 3.5 } else { 2.5 };
            let bottom_rule_height = if is_hovered { 2.5 } else { 1.5 };
            let bottom_rule_alpha = if is_hovered { 1.0 } else { 0.65 };
            let edge_width = if is_hovered { 2.0 } else { hairline };
            let edge_alpha = if is_hovered { 0.95 } else { 0.60 };
            let label = mark_type.map(MarkType::name).filter(|_| width_frac >= 0.02);

            let overlay = div()
                .debug_selector(move || format!("focal-range-{}-{index}", track_id.value()))
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(left_frac))
                .w(relative(width_frac))
                .overflow_hidden()
                .when(delete_mode, |el| el.cursor_pointer())
                // Translucent mark-type wash over clips and empty lane time.
                .bg(Hsla::from(rgb(line_color)).alpha(wash_alpha))
                // Bold luminous top accent bar.
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(top_bar_height))
                        .bg(rgb(line_color)),
                )
                // Bottom anchor rule.
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(px(bottom_rule_height))
                        .bg(Hsla::from(rgb(line_color)).alpha(bottom_rule_alpha)),
                )
                .when(show_left_edge, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .w(px(edge_width))
                            .bg(Hsla::from(rgb(line_color)).alpha(edge_alpha)),
                    )
                })
                .when(show_right_edge, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(px(edge_width))
                            .bg(Hsla::from(rgb(line_color)).alpha(edge_alpha)),
                    )
                })
                .when_some(label, |el, name| {
                    el.child(
                        div()
                            .debug_selector(move || {
                                format!("focal-range-label-{}-{index}", track_id.value())
                            })
                            .absolute()
                            .top(px(4.0))
                            .left(px(4.0))
                            .max_w(relative(0.92))
                            .px(px(4.0))
                            .py(px(1.0))
                            .rounded(px(2.0))
                            .bg(Hsla::from(rgb(label_bg)).alpha(0.68))
                            .text_size(px(9.0))
                            .line_height(px(11.0))
                            .text_color(rgb(line_color))
                            .line_clamp(1)
                            .text_ellipsis()
                            .child(theme::text(name)),
                    )
                })
                .when(is_hovered, |el| {
                    el.child(
                        div()
                            .debug_selector(move || {
                                format!("focal-range-hover-{}-{index}", track_id.value())
                            })
                            .absolute()
                            .inset_0()
                            .border_1()
                            .border_color(Hsla::from(rgb(hover_accent)).alpha(0.95)),
                    )
                });
            overlays.push(overlay.into_any_element());
        }
        overlays
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::ViewState;
    use crate::editor::edit_cursor::EditCursor;
    use crate::editor::playback_subviews::EditorWindowRoot;
    use crate::editor::time_selection::TimeSelection;
    use crate::editor::viewport::Viewport;
    use gpui::{
        AnyWindowHandle, AppContext, Empty, Entity, TestAppContext, VisualTestContext, size,
    };
    use hex_project::{BeatTime, Command, Created, Editor as ProjectEditor, Project};
    use hex_session::service::Service;
    use std::sync::Arc;
    use std::time::Instant;

    const TIMELINE_FRAMES: u64 = 384_000;

    fn view_state(project: Project, revision: u64) -> Arc<ViewState> {
        Arc::new(ViewState {
            canonical_audio_source: None,
            comparison_audio: None,
            project: Arc::new(project),
            waveforms: Default::default(),
            source_overviews: Default::default(),
            audio_clip_waveforms: Default::default(),
            midi_preview: Default::default(),
            gain_preview: Ok(Arc::new(hex_engine::GainAutomationPreview::default())),
            timeline_frames: TIMELINE_FRAMES,
            can_undo: false,
            can_redo: false,
            revision,
            unsaved: false,
            document_path: None,
        })
    }

    fn mount_hosted_window(
        cx: &mut TestAppContext,
        project: Project,
    ) -> (AnyWindowHandle, Entity<EditorView>) {
        cx.update(crate::editor::bind_editor_keys);
        let bootstrap = cx.add_window(|_, _| Empty);
        let handle: AnyWindowHandle = *bootstrap;
        let editor = cx
            .update_window(handle, |_, window, cx| {
                let service = Service::new(48_000, 32, 8_000_000).expect("test service");
                let root = window.replace_root(cx, |window, cx| {
                    let editor = cx.new(|cx| {
                        let mut view = EditorView::new(
                            window,
                            cx,
                            service,
                            Err("focal points ui test".into()),
                        );
                        while view.service.try_event().is_ok() {}
                        view.viewport = Some(Viewport::fit(TIMELINE_FRAMES));
                        view.state = Some(view_state(project, 1));
                        view
                    });
                    EditorWindowRoot::new(editor, cx)
                });
                root.read(cx).editor()
            })
            .expect("hosted root window");
        let deadline = crate::test_wait::hang_deadline();
        while editor.read_with(cx, |view, _| view.settings.playback.loading) {
            cx.run_until_parked();
            assert!(Instant::now() < deadline, "playback settings did not load");
        }
        (handle, editor)
    }

    #[gpui::test]
    fn quote_tap_toggles_focal_overlay_and_live_header_highlight_updates_without_rebuilding_editor(
        cx: &mut TestAppContext,
    ) {
        let mut model = ProjectEditor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(synth) = model
            .execute(Command::AddTrack {
                name: "synth".into(),
            })
            .unwrap()
        else {
            panic!("synth track");
        };
        let Created::Track(drums) = model
            .execute(Command::AddTrack {
                name: "drums".into(),
            })
            .unwrap()
        else {
            panic!("drums track");
        };

        let (handle, editor) = mount_hosted_window(cx, model.project().clone());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1200.0), px(720.0)));
        visual.run_until_parked();

        let tempo = model.project().tempo_map().clone();
        let beat2 = tempo
            .beat_to_frame(BeatTime::from_quarters(2).unwrap())
            .unwrap();
        let beat4 = tempo
            .beat_to_frame(BeatTime::from_quarters(4).unwrap())
            .unwrap();
        let beat5 = tempo
            .beat_to_frame(BeatTime::from_quarters(5).unwrap())
            .unwrap();
        let beat8 = tempo
            .beat_to_frame(BeatTime::from_quarters(8).unwrap())
            .unwrap();
        let beat10 = tempo
            .beat_to_frame(BeatTime::from_quarters(10).unwrap())
            .unwrap();

        // Select [beat 4, beat 8) on synth and tap `'`.
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.focus.focus(window);
                view.selected_track = Some(synth);
                view.interaction.time_selection = Some(TimeSelection {
                    anchor_track: Some(synth),
                    end_track: Some(synth),
                    anchor_frame: beat4,
                    end_frame: beat8,
                });
                cx.notify();
            });
        });
        visual.run_until_parked();

        let quote = gpui::Keystroke::parse("'").unwrap();
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: quote.clone(),
            is_held: false,
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("focal-mark-menu").is_some(),
            "pressing ' should open the mark-type dropdown menu"
        );
        visual.simulate_event(gpui::KeyUpEvent { keystroke: quote });
        visual.run_until_parked();
        assert!(visual.debug_bounds("focal-mark-menu").is_none());

        let enqueued = editor.read_with(&visual, |view, _| {
            view.test_probes.last_enqueued_edit.clone()
        });
        let Some(command @ Command::ToggleTrackFocalRange { .. }) = enqueued else {
            panic!("expected ToggleTrackFocalRange after tapping ', got {enqueued:?}");
        };
        model.execute(command).unwrap();
        assert_eq!(
            model.project().track(synth).unwrap().focal_ranges().len(),
            1
        );
        let foundation = model.project().mark_types()[0].id();
        assert_eq!(model.project().mark_types()[0].name(), "foundation");

        // Install updated project state + edit cursor at beat 4 -> lane overlay + label + header highlight appear.
        let updated = view_state(model.project().clone(), 2);
        editor.update(&mut visual, |view, cx| {
            view.state = Some(updated);
            view.interaction.time_selection = None;
            view.interaction.edit_cursor = Some(EditCursor {
                track: Some(synth),
                frame: beat4,
                generation: view.project_generation,
                pulse_color: theme::color(theme::PaletteRole::Text),
                pulse_started: Instant::now(),
            });
            cx.notify();
        });
        visual.run_until_parked();

        let synth_header_sel: &'static str =
            Box::leak(format!("focal-track-header-{}", synth.value()).into_boxed_str());
        let drums_header_sel: &'static str =
            Box::leak(format!("focal-track-header-{}", drums.value()).into_boxed_str());
        let synth_range_sel: &'static str =
            Box::leak(format!("focal-range-{}-0", synth.value()).into_boxed_str());
        let synth_label_sel: &'static str =
            Box::leak(format!("focal-range-label-{}-0", synth.value()).into_boxed_str());

        assert!(
            visual.debug_bounds(synth_range_sel).is_some(),
            "expected focal range overlay on synth lane"
        );
        assert!(
            visual.debug_bounds(synth_label_sel).is_some(),
            "expected mark-type label pill inside wide focal range overlay"
        );
        assert!(visual.debug_bounds(synth_header_sel).is_some());
        assert!(visual.debug_bounds(drums_header_sel).is_none());

        // Clear stopped edit cursor so offline playhead drives real-time header updates.
        editor.update(&mut visual, |view, cx| {
            view.interaction.edit_cursor = None;
            view.audio_pub.offline_cursor = beat2;
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds(synth_header_sel).is_none());

        // Advance playhead into [beat 4, beat 8) and tick sibling playback subviews only.
        let editor_renders_before = editor.read_with(&visual, |view, _| view.render_count);
        let focal_renders_before = editor.read_with(&visual, |view, cx| {
            view.playback_subviews
                .subview_render_counts(cx)
                .focal_headers
        });
        editor.update(&mut visual, |view, cx| {
            view.audio_pub.offline_cursor = beat5;
            assert!(view.sync_playhead_and_position_subviews(cx, true));
        });
        visual.run_until_parked();

        let editor_renders_after = editor.read_with(&visual, |view, _| view.render_count);
        let focal_renders_after = editor.read_with(&visual, |view, cx| {
            view.playback_subviews
                .subview_render_counts(cx)
                .focal_headers
        });
        assert_eq!(
            editor_renders_after, editor_renders_before,
            "entering a focal range must not rebuild EditorView"
        );
        assert!(
            focal_renders_after > focal_renders_before,
            "expected sibling FocalHeadersView to repaint when entering focal range"
        );
        assert!(
            visual.debug_bounds(synth_header_sel).is_some(),
            "expected sibling FocalHeadersView to highlight synth header at beat 5"
        );
        assert!(visual.debug_bounds(drums_header_sel).is_none());
        assert_eq!(
            editor.read_with(&visual, |view, _| view.active_focal_tracks()),
            BTreeMap::from([(
                synth,
                theme::element_colors(model.project().mark_type(foundation).unwrap().color())
                    .accent
            )])
        );

        // Advance playhead past beat 8: highlight clears without rebuilding EditorView.
        editor.update(&mut visual, |view, cx| {
            view.audio_pub.offline_cursor = beat10;
            assert!(view.sync_playhead_and_position_subviews(cx, true));
        });
        visual.run_until_parked();
        assert_eq!(
            editor.read_with(&visual, |view, _| view.render_count),
            editor_renders_before
        );
        assert!(
            visual.debug_bounds(synth_header_sel).is_none(),
            "expected sibling FocalHeadersView to clear highlight after beat 8"
        );
    }

    #[gpui::test]
    fn hold_quote_dropdown_navigates_with_arrows_and_applies_selected_type_on_release(
        cx: &mut TestAppContext,
    ) {
        let mut model = ProjectEditor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(synth) = model
            .execute(Command::AddTrack {
                name: "synth".into(),
            })
            .unwrap()
        else {
            panic!("synth track");
        };
        let tempo = model.project().tempo_map().clone();
        let q4 = BeatTime::from_quarters(4).unwrap();
        let q8 = BeatTime::from_quarters(8).unwrap();
        let beat4 = tempo.beat_to_frame(q4).unwrap();
        let beat8 = tempo.beat_to_frame(q8).unwrap();

        let (handle, editor) = mount_hosted_window(cx, model.project().clone());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1200.0), px(720.0)));
        visual.run_until_parked();

        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.focus.focus(window);
                view.selected_track = Some(synth);
                view.interaction.time_selection = Some(TimeSelection {
                    anchor_track: Some(synth),
                    end_track: Some(synth),
                    anchor_frame: beat4,
                    end_frame: beat8,
                });
                cx.notify();
            });
        });
        visual.run_until_parked();

        // Hold `'`, send an OS key-repeat event, arrow down twice (0 -> 1 -> 2 = "motion"), release `'`.
        let quote = gpui::Keystroke::parse("'").unwrap();
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: quote.clone(),
            is_held: false,
        });
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: quote.clone(),
            is_held: true,
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("focal-mark-menu").is_some());
        assert!(visual.debug_bounds("mark-type-row-active-0").is_some());

        let down = gpui::Keystroke::parse("down").unwrap();
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: down.clone(),
            is_held: false,
        });
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: down,
            is_held: false,
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("mark-type-row-active-2").is_some());

        visual.simulate_event(gpui::KeyUpEvent { keystroke: quote });
        visual.run_until_parked();

        let enqueued = editor.read_with(&visual, |view, _| {
            view.test_probes.last_enqueued_edit.clone()
        });
        assert!(
            matches!(
                enqueued,
                Some(Command::ToggleTrackFocalRange {
                    ref tracks,
                    start,
                    end,
                    mark_type: FocalMarkTarget::Starter(2),
                }) if tracks == &[synth] && start == q4 && end == q8
            ),
            "expected Starter(2) (motion) on release, got {enqueued:?}"
        );
    }

    #[gpui::test]
    fn hold_quote_lights_up_hovered_focal_mark_and_deletes_on_click(cx: &mut TestAppContext) {
        let mut model = ProjectEditor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(synth) = model
            .execute(Command::AddTrack {
                name: "synth".into(),
            })
            .unwrap()
        else {
            panic!("synth track");
        };
        let Created::Track(drums) = model
            .execute(Command::AddTrack {
                name: "drums".into(),
            })
            .unwrap()
        else {
            panic!("drums track");
        };
        let q4 = BeatTime::from_quarters(4).unwrap();
        let q8 = BeatTime::from_quarters(8).unwrap();
        let q12 = BeatTime::from_quarters(12).unwrap();
        let q16 = BeatTime::from_quarters(16).unwrap();
        model
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![synth],
                start: q4,
                end: q8,
                mark_type: FocalMarkTarget::Starter(0),
            })
            .unwrap();
        let default_mark = model.project().mark_types()[0].id();
        model
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![synth],
                start: q12,
                end: q16,
                mark_type: FocalMarkTarget::Existing(default_mark),
            })
            .unwrap();

        let tempo = model.project().tempo_map().clone();
        let beat4 = tempo.beat_to_frame(q4).unwrap();
        let beat8 = tempo.beat_to_frame(q8).unwrap();

        let (handle, editor) = mount_hosted_window(cx, model.project().clone());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1200.0), px(720.0)));
        visual.run_until_parked();

        // Keep an active time selection on drums so we prove hold-`'` delete does
        // not accidentally toggle drums on key release, while a quick tap still does.
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.viewport = None;
                view.focus.focus(window);
                view.selected_track = Some(drums);
                view.interaction.time_selection = Some(TimeSelection {
                    anchor_track: Some(drums),
                    end_track: Some(drums),
                    anchor_frame: beat4,
                    end_frame: beat8,
                });
                cx.notify();
            });
        });
        visual.run_until_parked();

        let range0_sel: &'static str =
            Box::leak(format!("focal-range-{}-0", synth.value()).into_boxed_str());
        let range1_sel: &'static str =
            Box::leak(format!("focal-range-{}-1", synth.value()).into_boxed_str());
        let hover0_sel: &'static str =
            Box::leak(format!("focal-range-hover-{}-0", synth.value()).into_boxed_str());
        let hover1_sel: &'static str =
            Box::leak(format!("focal-range-hover-{}-1", synth.value()).into_boxed_str());

        let bounds0 = visual
            .debug_bounds(range0_sel)
            .expect("first focal range bounds");
        let bounds1 = visual
            .debug_bounds(range1_sel)
            .expect("second focal range bounds");
        let center0 = bounds0.center();
        let center1 = bounds1.center();

        // Hovering before holding `'` must not light up any focal mark.
        visual.simulate_mouse_move(center0, None, gpui::Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds(hover0_sel).is_none());
        assert!(visual.debug_bounds(hover1_sel).is_none());

        // Press and hold `'`: the mark already under the cursor lights up immediately.
        let quote = gpui::Keystroke::parse("'").unwrap();
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: quote.clone(),
            is_held: false,
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(hover0_sel).is_some(),
            "hovered focal mark should light up immediately when holding '"
        );
        assert!(visual.debug_bounds(hover1_sel).is_none());

        // Moving to the second focal mark lights up the second mark only.
        visual.simulate_mouse_move(center1, None, gpui::Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds(hover0_sel).is_none());
        assert!(
            visual.debug_bounds(hover1_sel).is_some(),
            "second focal mark should light up on hover while holding '"
        );

        // Moving back to the first focal mark and clicking deletes it.
        visual.simulate_mouse_move(center0, None, gpui::Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds(hover0_sel).is_some());

        visual.simulate_click(center0, gpui::Modifiers::default());
        visual.run_until_parked();

        let enqueued = editor.read_with(&visual, |view, _| {
            view.test_probes.last_enqueued_edit.clone()
        });
        assert!(
            matches!(
                enqueued,
                Some(Command::RemoveTrackFocalRange {
                    track,
                    start,
                    end,
                }) if track == synth && start == q4 && end == q8
            ),
            "clicking hovered focal mark while holding ' must enqueue its removal, got {enqueued:?}"
        );
        assert!(
            editor.read_with(&visual, |view, _| view.interaction.edit_cursor.is_none()),
            "clicking to delete a focal mark must not place the edit cursor"
        );

        // Clicking the same mark again before the next revision must not double-delete it.
        editor.update(&mut visual, |view, _| {
            view.test_probes.last_enqueued_edit = None;
        });
        visual.simulate_click(center0, gpui::Modifiers::default());
        visual.run_until_parked();
        assert!(
            editor.read_with(&visual, |view, _| {
                view.test_probes.last_enqueued_edit.is_none()
            }),
            "repeat click on already-submitted deletion must not re-submit"
        );

        // Apply removal to the model and install the new revision.
        model
            .execute(Command::RemoveTrackFocalRange {
                track: synth,
                start: q4,
                end: q8,
            })
            .unwrap();
        assert_eq!(
            model.project().track(synth).unwrap().focal_ranges(),
            &[FocalRange::new(q12, q16, default_mark).unwrap()]
        );
        let updated = view_state(model.project().clone(), 2);
        editor.update(&mut visual, |view, cx| {
            view.state = Some(updated);
            cx.notify();
        });
        visual.run_until_parked();

        // Releasing `'` after deleting must NOT toggle drums' selection.
        visual.simulate_event(gpui::KeyUpEvent {
            keystroke: quote.clone(),
        });
        visual.run_until_parked();
        assert!(
            editor.read_with(&visual, |view, _| {
                view.test_probes.last_enqueued_edit.is_none()
            }),
            "releasing ' after deleting a focal mark must not toggle selection"
        );
        assert!(editor.read_with(&visual, |view, _| !view.is_focal_delete_mode()));

        // Holding `'`, hovering the remaining mark, then pressing Escape cancels without toggling.
        visual.simulate_mouse_move(center1, None, gpui::Modifiers::default());
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: quote.clone(),
            is_held: false,
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds(hover0_sel).is_some());
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("escape").unwrap(),
            is_held: false,
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds(hover0_sel).is_none());
        visual.simulate_event(gpui::KeyUpEvent {
            keystroke: quote.clone(),
        });
        visual.run_until_parked();
        assert!(editor.read_with(&visual, |view, _| {
            view.test_probes.last_enqueued_edit.is_none()
        }));

        // Quick tap of `'` (KeyDown + KeyUp without clicking) still toggles drums' selection.
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: quote.clone(),
            is_held: false,
        });
        visual.simulate_event(gpui::KeyUpEvent { keystroke: quote });
        visual.run_until_parked();
        let tapped = editor.read_with(&visual, |view, _| {
            view.test_probes.last_enqueued_edit.clone()
        });
        assert!(
            matches!(
                tapped,
                Some(Command::ToggleTrackFocalRange {
                    ref tracks,
                    start,
                    end,
                    ..
                }) if tracks == &[drums] && start == q4 && end == q8
            ),
            "tapping ' without clicking a mark must still toggle the active selection, got {tapped:?}"
        );
    }

    #[gpui::test]
    fn pinned_mark_menu_supports_inline_add_rename_recolor_and_delete(cx: &mut TestAppContext) {
        let mut model = ProjectEditor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(_track) = model
            .execute(Command::AddTrack {
                name: "bass".into(),
            })
            .unwrap()
        else {
            panic!("track");
        };
        let Created::MarkType(first_id) = model
            .execute(Command::AddMarkType {
                name: "foundation".into(),
                color: ElementColor::Orange,
            })
            .unwrap()
        else {
            panic!("mark type");
        };

        let (handle, editor) = mount_hosted_window(cx, model.project().clone());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1200.0), px(720.0)));
        visual.run_until_parked();

        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.focus.focus(window);
                cx.notify();
            });
        });
        visual.run_until_parked();

        // Hold `'` to open menu, click `+ add` -> menu pins open even after releasing `'`.
        let quote = gpui::Keystroke::parse("'").unwrap();
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: quote.clone(),
            is_held: false,
        });
        visual.run_until_parked();

        let add_btn = visual
            .debug_bounds("mark-type-add-button")
            .expect("add mark type button");
        visual.simulate_click(add_btn.center(), gpui::Modifiers::default());
        visual.run_until_parked();

        visual.simulate_event(gpui::KeyUpEvent { keystroke: quote });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("mark-type-inline-editor").is_some(),
            "releasing ' must keep pinned inline mark editor open"
        );

        // Select cyan swatch, type "groove", click save -> AddMarkType enqueued.
        let cyan = visual
            .debug_bounds("mark-type-swatch-cyan")
            .expect("cyan swatch");
        visual.simulate_click(cyan.center(), gpui::Modifiers::default());
        editor.update(&mut visual, |view, cx| {
            if let Some(menu) = &view.focal_delete.menu
                && let Some(MarkTypeInlineEdit::Add { input, .. }) = &menu.editing
            {
                input.update(cx, |input, cx| input.set_text("groove", cx));
            }
            cx.notify();
        });
        visual.run_until_parked();

        let save_btn = visual
            .debug_bounds("mark-type-edit-save")
            .expect("save button");
        visual.simulate_click(save_btn.center(), gpui::Modifiers::default());
        visual.run_until_parked();

        let added = editor.read_with(&visual, |view, _| {
            view.test_probes.last_enqueued_edit.clone()
        });
        assert!(
            matches!(
                added,
                Some(Command::AddMarkType {
                    ref name,
                    color: ElementColor::Cyan,
                }) if name == "groove"
            ),
            "expected AddMarkType(groove, Cyan), got {added:?}"
        );

        // Click edit on row 0, rename to "sub" + Rose, press Enter -> UpdateMarkType enqueued.
        let edit_btn = visual
            .debug_bounds("mark-type-edit-0")
            .expect("edit row 0 button");
        visual.simulate_click(edit_btn.center(), gpui::Modifiers::default());
        visual.run_until_parked();

        let rose = visual
            .debug_bounds("mark-type-swatch-rose")
            .expect("rose swatch");
        visual.simulate_click(rose.center(), gpui::Modifiers::default());
        editor.update(&mut visual, |view, cx| {
            if let Some(menu) = &view.focal_delete.menu
                && let Some(MarkTypeInlineEdit::Rename { input, .. }) = &menu.editing
            {
                input.update(cx, |input, cx| input.set_text("sub", cx));
            }
            cx.notify();
        });
        visual.run_until_parked();
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
            is_held: false,
        });
        visual.run_until_parked();

        let updated = editor.read_with(&visual, |view, _| {
            view.test_probes.last_enqueued_edit.clone()
        });
        assert!(
            matches!(
                updated,
                Some(Command::UpdateMarkType {
                    mark_type,
                    ref name,
                    color: ElementColor::Rose,
                }) if mark_type == first_id && name == "sub"
            ),
            "expected UpdateMarkType(first_id, sub, Rose), got {updated:?}"
        );

        // Click delete on row 0 -> RemoveMarkType enqueued.
        let delete_btn = visual
            .debug_bounds("mark-type-delete-0")
            .expect("delete row 0 button");
        visual.simulate_click(delete_btn.center(), gpui::Modifiers::default());
        visual.run_until_parked();
        let removed = editor.read_with(&visual, |view, _| {
            view.test_probes.last_enqueued_edit.clone()
        });
        assert!(
            matches!(removed, Some(Command::RemoveMarkType(id)) if id == first_id),
            "expected RemoveMarkType(first_id), got {removed:?}"
        );
    }

    #[gpui::test]
    fn toolbar_toggle_hides_and_shows_lane_overlays_and_header_spotlights(cx: &mut TestAppContext) {
        let mut model = ProjectEditor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(synth) = model
            .execute(Command::AddTrack {
                name: "synth".into(),
            })
            .unwrap()
        else {
            panic!("synth track");
        };
        let q4 = BeatTime::from_quarters(4).unwrap();
        let q8 = BeatTime::from_quarters(8).unwrap();
        model
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![synth],
                start: q4,
                end: q8,
                mark_type: FocalMarkTarget::Starter(0),
            })
            .unwrap();
        let beat5 = model
            .project()
            .tempo_map()
            .beat_to_frame(BeatTime::from_quarters(5).unwrap())
            .unwrap();

        let (handle, editor) = mount_hosted_window(cx, model.project().clone());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1200.0), px(720.0)));
        visual.run_until_parked();

        editor.update(&mut visual, |view, cx| {
            view.audio_pub.offline_cursor = beat5;
            view.sync_playhead_and_position_subviews(cx, true);
            cx.notify();
        });
        visual.run_until_parked();

        let synth_range_sel: &'static str =
            Box::leak(format!("focal-range-{}-0", synth.value()).into_boxed_str());
        let synth_header_sel: &'static str =
            Box::leak(format!("focal-track-header-{}", synth.value()).into_boxed_str());

        assert!(visual.debug_bounds(synth_range_sel).is_some());
        assert!(visual.debug_bounds(synth_header_sel).is_some());

        // Click the toolbar track-marks toggle to hide all visual marks.
        let toggle = visual
            .debug_bounds("track-marks-control")
            .expect("track marks toolbar toggle");
        visual.simulate_click(toggle.center(), gpui::Modifiers::default());
        visual.run_until_parked();

        assert!(visual.debug_bounds(synth_range_sel).is_none());
        assert!(visual.debug_bounds(synth_header_sel).is_none());
        assert!(
            editor.read_with(&visual, |view, _| view
                .test_probes
                .last_enqueued_edit
                .is_none()),
            "hiding marks must not mutate project state"
        );

        // Click again to show all visual marks.
        visual.simulate_click(toggle.center(), gpui::Modifiers::default());
        visual.run_until_parked();

        assert!(visual.debug_bounds(synth_range_sel).is_some());
        assert!(visual.debug_bounds(synth_header_sel).is_some());
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use hex_preferences::{RgbColor, ThemePreferences};

    struct RestoreTheme(ThemePreferences);

    impl Drop for RestoreTheme {
        fn drop(&mut self) {
            theme::apply_preferences(self.0);
        }
    }

    #[test]
    fn focal_color_tracks_theme_secondary_color() {
        let _restore = RestoreTheme(theme::preferences());
        let defaults = ThemePreferences::default();
        theme::apply_preferences(defaults);
        assert_eq!(focal_color(), defaults.secondary.packed());
        assert_eq!(focal_color(), theme::color(theme::PaletteRole::Secondary));

        let custom = ThemePreferences {
            secondary: RgbColor::new(0x61, 0xdf, 0xd5),
            ..defaults
        };
        theme::apply_preferences(custom);
        assert_eq!(focal_color(), 0x61dfd5);
    }

    #[test]
    fn focal_hover_color_brightens_accent_toward_white() {
        let base = 0x4080c0;
        let hovered = focal_hover_color(base);
        assert!((hovered >> 16) & 0xff > (base >> 16) & 0xff);
        assert!((hovered >> 8) & 0xff > (base >> 8) & 0xff);
        assert!(hovered & 0xff > base & 0xff);
    }
}
