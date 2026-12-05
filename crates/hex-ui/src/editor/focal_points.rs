//! Visual Arrangement track marks:
//! - Tap `'` to toggle mark brush mode on/off (click/drag track lanes to paint,
//!   click same-type mark or Alt-click/drag to erase).
//! - Hold `'` to open the lightweight brush selector and pick the active mark type.
//! - Left-click the toolbar `'` toggle to show/hide track marks; right-click it to
//!   open the mark-type editor modal (add, rename, recolor, delete).
//! - Color-coded lane overlays with labels and live playhead/play-mark track-header
//!   spotlighting.
mod brush;
mod menu;

use super::{EditorMode, EditorView, ViewState, transport::MiniTooltip, viewport::Viewport};
use crate::theme;
use gpui::{
    AnyElement, Context, Div, Entity, Hsla, KeyDownEvent, KeyUpEvent, MouseButton, Pixels, Point,
    Subscription, Task, Window, div, prelude::*, px, relative, rgb,
};
use hex_project::{
    ElementColor, FocalMarkTarget, FocalRange, MarkType, MarkTypeId, Track, TrackId,
};
use hex_widgets::{TextInput, Toggle, ToggleAppearance, ToggleChanged, ToggleConfig};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Delay before holding `'` opens the floating brush selector instead of acting as a quick tap.
pub(super) const HOLD_PICKER_DELAY: Duration = Duration::from_millis(180);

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

pub(super) struct FocalKeyHold {
    pub(super) anchor: Point<Pixels>,
    pub(super) picker_open: bool,
    pub(super) highlighted: usize,
    pub(super) committed: bool,
    pub(super) generation: u64,
    pub(super) _hold_task: Option<Task<()>>,
}

pub(super) struct MarkTypeEditorModal {
    pub(super) editing: Option<MarkTypeInlineEdit>,
}

pub(super) struct FocalDeleteState {
    pub(super) show_marks: bool,
    pub(super) brush_active: bool,
    marks_toggle: Option<Entity<Toggle>>,
    marks_toggle_subscription: Option<Subscription>,
    pub(super) active_mark_type: Option<MarkTypeId>,
    pub(super) pending_active_starter: Option<usize>,
    pub(super) pending_starter_action: Option<PendingStarterAction>,
    hold_generation: u64,
    pub(super) key_hold: Option<FocalKeyHold>,
    pub(super) editor_modal: Option<MarkTypeEditorModal>,
    brush_stroke: Option<brush::FocalBrushStroke>,
    pub(super) hovered: Option<FocalRangeTarget>,
    pub(super) consumed_mouse_down: bool,
}

impl Default for FocalDeleteState {
    fn default() -> Self {
        Self {
            show_marks: true,
            brush_active: false,
            marks_toggle: None,
            marks_toggle_subscription: None,
            active_mark_type: None,
            pending_active_starter: None,
            pending_starter_action: None,
            hold_generation: 0,
            key_hold: None,
            editor_modal: None,
            brush_stroke: None,
            hovered: None,
            consumed_mouse_down: false,
        }
    }
}

impl FocalDeleteState {
    pub(super) fn is_picker_open(&self) -> bool {
        self.key_hold.as_ref().is_some_and(|hold| hold.picker_open)
    }

    pub(super) fn is_editor_open(&self) -> bool {
        self.editor_modal.is_some()
    }

    pub(super) fn is_editing(&self) -> bool {
        self.editor_modal
            .as_ref()
            .is_some_and(|modal| modal.editing.is_some())
    }
}

pub(super) fn focal_color(theme: impl theme::ThemeSource) -> u32 {
    theme::color_in(theme, theme::PaletteRole::Secondary)
}

pub(super) fn mark_type_accent(
    theme: impl theme::ThemeSource,
    project: &hex_project::Project,
    mark_type: MarkTypeId,
) -> u32 {
    let active_theme = theme.active_theme();
    project.mark_type(mark_type).map_or_else(
        || focal_color(active_theme),
        |mt| theme::element_colors(active_theme, mt.color()).accent,
    )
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
    pub(in crate::editor) fn is_focal_mark_editor_open(&self) -> bool {
        self.interaction.focal_delete.is_editor_open()
    }

    pub(in crate::editor) fn is_mark_brush_mode(&self) -> bool {
        self.interaction.focal_delete.brush_active
            && self.mode == EditorMode::Arrangement
            && !self.has_blocking_overlay()
            && !self.interaction.focal_delete.is_picker_open()
    }

    pub(super) fn remember_active_mark_target(&mut self, target: FocalMarkTarget) {
        match target {
            FocalMarkTarget::Existing(id) => {
                self.interaction.focal_delete.active_mark_type = Some(id);
                self.interaction.focal_delete.pending_active_starter = None;
            }
            FocalMarkTarget::Starter(index) => {
                self.interaction.focal_delete.active_mark_type = None;
                self.interaction.focal_delete.pending_active_starter = Some(index);
            }
        }
    }

    pub(super) fn select_mark_brush_target(
        &mut self,
        target: FocalMarkTarget,
        activate_brush: bool,
        cx: &mut Context<Self>,
    ) {
        self.remember_active_mark_target(target);
        if activate_brush {
            self.set_mark_brush_active(true, cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn set_mark_brush_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if active {
            if !self.interaction.focal_delete.show_marks {
                self.set_track_marks_visible(true, cx);
            }
            self.interaction.focal_delete.brush_active = true;
            let (_, _, name) = self.active_brush_visual(&*cx);
            self.status = format!("mark brush: {name} · drag to paint · hold ' to pick");
        } else {
            self.interaction.focal_delete.brush_active = false;
            self.cancel_focal_brush();
            self.interaction.focal_delete.hovered = None;
        }
        cx.notify();
    }

    pub(super) fn active_brush_visual(
        &self,
        theme: impl theme::ThemeSource,
    ) -> (FocalMarkTarget, u32, String) {
        let active_theme = theme.active_theme();
        let items = self.mark_menu_items();
        let index = self.active_mark_menu_index(&items);
        if let Some(entry) = items.get(index) {
            return (
                entry.target,
                theme::element_colors(active_theme, entry.color).accent,
                entry.name.clone(),
            );
        }
        let target = self.default_focal_mark_target();
        (target, focal_color(active_theme), String::new())
    }

    /// Toolbar toggle button to show or hide all visual track marks (left-click),
    /// open the mark-type editor modal (right-click), and indicate active brush mode.
    pub(super) fn track_marks_toggle(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        if self.interaction.focal_delete.marks_toggle.is_none() {
            let Ok(config) = ToggleConfig::new(
                "track-marks-toggle",
                theme::text("'"),
                self.interaction.focal_delete.show_marks,
                theme::control_style(active_theme),
            ) else {
                return div().id("track-marks-toolbar-group");
            };
            let toggle = cx.new(|cx| {
                Toggle::from_config(cx, config.with_appearance(ToggleAppearance::CompactButton))
            });
            toggle.update(cx, |toggle, cx| toggle.set_tab_navigation(true, cx));
            let sub = cx.subscribe(&toggle, |view, _, event: &ToggleChanged, cx| {
                if view.interaction.focal_delete.show_marks != event.checked {
                    view.set_track_marks_visible(event.checked, cx);
                }
            });
            self.interaction.focal_delete.marks_toggle = Some(toggle);
            self.interaction.focal_delete.marks_toggle_subscription = Some(sub);
        }
        if let Some(toggle) = &self.interaction.focal_delete.marks_toggle {
            toggle.update(cx, |toggle, cx| {
                toggle.set_checked(self.interaction.focal_delete.show_marks, cx);
                let _ = toggle.set_external_style(theme::control_style(active_theme), cx);
            });
        }
        let tooltip_label = if self.interaction.focal_delete.show_marks {
            "hide track marks · ' brush · hold ' pick · right-click edit"
        } else {
            "show track marks · ' brush · hold ' pick · right-click edit"
        };
        let brush_mode = self.is_mark_brush_mode();
        let (_, brush_accent, brush_name) = self.active_brush_visual(active_theme);
        let toggle_button = div()
            .id("track-marks-control")
            .debug_selector(|| "track-marks-control".into())
            .flex()
            .items_center()
            .w(px(20.0))
            .h(px(20.0))
            .flex_shrink_0()
            .when(brush_mode, |el| {
                el.rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                    .border_1()
                    .border_color(rgb(brush_accent))
            })
            .children(self.interaction.focal_delete.marks_toggle.clone())
            .tooltip(move |_, cx| {
                cx.new(|_| MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text(tooltip_label),
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, _, window, cx| {
                    cx.stop_propagation();
                    view.open_mark_type_editor(window, cx);
                }),
            )
            .on_click(|_, _, cx| cx.stop_propagation());

        let brush_pill = brush_mode.then(|| {
            let text_color = theme::color_in(active_theme, theme::PaletteRole::Text);
            div()
                .id("track-marks-brush-pill")
                .debug_selector(|| "track-marks-brush-pill".into())
                .flex()
                .items_center()
                .gap(px(4.0))
                .h(px(20.0))
                .max_w(px(110.0))
                .px(px(5.0))
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .bg(Hsla::from(rgb(brush_accent)).alpha(0.20))
                .border_1()
                .border_color(Hsla::from(rgb(brush_accent)).alpha(0.75))
                .cursor_pointer()
                .flex_shrink_0()
                .child(
                    div()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(rgb(brush_accent)),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(10.0))
                        .text_color(rgb(text_color))
                        .line_clamp(1)
                        .text_ellipsis()
                        .child(theme::text(brush_name)),
                )
                .tooltip(|_, cx| {
                    cx.new(|_| MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: theme::text(
                            "mark brush active · click or ' to exit · right-click edit",
                        ),
                    })
                    .into()
                })
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.open_mark_type_editor(window, cx);
                    }),
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    cx.stop_propagation();
                    view.set_mark_brush_active(false, cx);
                }))
        });

        div()
            .id("track-marks-toolbar-group")
            .flex()
            .items_center()
            .gap(px(3.0))
            .flex_shrink_0()
            .child(toggle_button)
            .children(brush_pill)
    }

    pub(super) fn set_track_marks_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.interaction.focal_delete.show_marks == visible {
            return;
        }
        self.interaction.focal_delete.show_marks = visible;
        if !visible {
            self.interaction.focal_delete.brush_active = false;
            self.cancel_focal_brush();
            self.interaction.focal_delete.hovered = None;
        }
        let active = self.active_focal_tracks(&*cx);
        let focal_entity = self.audio_pub.playback_subviews.focal_headers.clone();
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
    pub(super) fn active_focal_tracks(
        &self,
        theme: impl theme::ThemeSource,
    ) -> BTreeMap<TrackId, u32> {
        let active_theme = theme.active_theme();
        if !self.interaction.focal_delete.show_marks {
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
                Some((
                    track.id(),
                    mark_type_accent(active_theme, &state.project, mark_type),
                ))
            })
            .collect()
    }

    pub(super) fn current_track_focal_color(
        &self,
        track_id: TrackId,
        theme: impl theme::ThemeSource,
    ) -> Option<u32> {
        if !self.interaction.focal_delete.show_marks {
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
        Some(mark_type_accent(theme, &state.project, mark_type))
    }

    fn default_focal_mark_target(&self) -> FocalMarkTarget {
        if let Some(state) = self.state.as_ref() {
            if let Some(active) = self.interaction.focal_delete.active_mark_type
                && state.project.mark_type(active).is_some()
            {
                return FocalMarkTarget::Existing(active);
            }
            if let Some(starter) = self.interaction.focal_delete.pending_active_starter
                && state.project.mark_types().is_empty()
                && starter < hex_project::DEFAULT_MARK_TYPES.len()
            {
                return FocalMarkTarget::Starter(starter);
            }
            if let Some(first) = state.project.mark_types().first() {
                return FocalMarkTarget::Existing(first.id());
            }
        }
        FocalMarkTarget::Starter(
            self.interaction
                .focal_delete
                .pending_active_starter
                .unwrap_or(0),
        )
    }

    /// Toggle mark brush mode via the `ToggleFocalPoint` action.
    pub(super) fn toggle_focal_point(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if !self.focal_key_context_valid(window, cx) {
            return false;
        }
        self.set_mark_brush_active(!self.interaction.focal_delete.brush_active, cx);
        true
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
            || self.timeline_nav.sections.held()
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

    /// Handle `'` tap-toggle / hold-brush-picker, picker arrow navigation,
    /// mark-type editor modal Enter/Escape, and brush-mode Escape cancellation.
    pub(super) fn focal_delete_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.interaction.focal_delete.is_editing() {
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

        if self.interaction.focal_delete.is_editor_open() {
            if event.keystroke.key == "escape" {
                self.close_mark_type_editor(window, cx);
                return true;
            }
            return false;
        }

        if self.interaction.focal_delete.key_hold.is_some() {
            if event.keystroke.key == "escape" {
                self.interaction.focal_delete.key_hold = None;
                self.focus.focus(window);
                return true;
            }
            if event.keystroke.modifiers == gpui::Modifiers::default() {
                if event.keystroke.key == "up" {
                    return self.step_mark_menu_highlight(-1);
                }
                if event.keystroke.key == "down" {
                    return self.step_mark_menu_highlight(1);
                }
            }
        }

        if event.keystroke.key != "'" || event.keystroke.modifiers != gpui::Modifiers::default() {
            return false;
        }
        if let Some(hold) = &mut self.interaction.focal_delete.key_hold {
            if event.is_held && !hold.picker_open && !hold.committed {
                hold.picker_open = true;
                hold._hold_task = None;
            }
            return true;
        }
        if event.is_held || !self.focal_key_context_valid(window, cx) {
            return false;
        }

        let items = self.mark_menu_items();
        let highlighted = self.active_mark_menu_index(&items);
        let anchor = window.mouse_position();
        self.interaction.focal_delete.hold_generation = self
            .interaction
            .focal_delete
            .hold_generation
            .wrapping_add(1);
        let generation = self.interaction.focal_delete.hold_generation;
        let hold_task = cx.spawn(async move |view, cx| {
            cx.background_executor().timer(HOLD_PICKER_DELAY).await;
            let _ = view.update(cx, |view, cx| {
                if let Some(hold) = &mut view.interaction.focal_delete.key_hold
                    && hold.generation == generation
                    && !hold.picker_open
                    && !hold.committed
                {
                    hold.picker_open = true;
                    hold._hold_task = None;
                    cx.notify();
                }
            });
        });
        self.interaction.focal_delete.key_hold = Some(FocalKeyHold {
            anchor,
            picker_open: false,
            highlighted,
            committed: false,
            generation,
            _hold_task: Some(hold_task),
        });
        true
    }

    pub(super) fn focal_delete_key_up(
        &mut self,
        event: &KeyUpEvent,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key != "'" {
            return false;
        }
        let Some(hold) = self.interaction.focal_delete.key_hold.take() else {
            return false;
        };
        if hold.committed || self.mode != EditorMode::Arrangement {
            return true;
        }
        if hold.picker_open {
            let items = self.mark_menu_items();
            let target = items
                .get(hold.highlighted)
                .map(|entry| entry.target)
                .unwrap_or_else(|| self.default_focal_mark_target());
            self.select_mark_brush_target(target, true, cx);
        } else {
            self.set_mark_brush_active(!self.interaction.focal_delete.brush_active, cx);
        }
        true
    }

    /// Cancel transient held key/stroke/hover state (used on blur, deactivate, resize)
    /// without clearing persistent brush mode or an open mark-type editor modal.
    pub(super) fn cancel_focal_transient(&mut self) -> bool {
        let stroke_cancelled = self.cancel_focal_brush();
        self.interaction.focal_delete.key_hold.take().is_some()
            || self.interaction.focal_delete.hovered.take().is_some()
            || std::mem::take(&mut self.interaction.focal_delete.consumed_mouse_down)
            || stroke_cancelled
    }

    /// Cancel all focal UI state when leaving Arrangement mode.
    pub(super) fn cancel_focal_on_mode_change(&mut self) -> bool {
        let transient = self.cancel_focal_transient();
        let modal = self.interaction.focal_delete.editor_modal.take().is_some();
        let pending = self
            .interaction
            .focal_delete
            .pending_starter_action
            .take()
            .is_some();
        transient || modal || pending
    }

    /// Progressive Escape handling: inline edit -> editor modal -> held `'` ->
    /// active brush stroke -> exit brush mode.
    pub(super) fn cancel_focal_for_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.interaction.focal_delete.is_editing() {
            self.cancel_mark_type_edit(window, cx);
            return true;
        }
        if self.interaction.focal_delete.is_editor_open() {
            self.close_mark_type_editor(window, cx);
            return true;
        }
        if self.interaction.focal_delete.key_hold.take().is_some() {
            self.focus.focus(window);
            return true;
        }
        if self.cancel_focal_brush() {
            return true;
        }
        if self.interaction.focal_delete.brush_active {
            self.set_mark_brush_active(false, cx);
            return true;
        }
        false
    }

    /// Hit-test visible Arrangement mark ranges at window pointer `(x, y)`
    /// using the exact lane and viewport geometry rendered by [`Self::focal_lane_overlays`].
    pub(super) fn hit_test_focal_range(&self, x: f32, y: f32) -> Option<FocalRangeTarget> {
        if !self.interaction.focal_delete.show_marks
            || self.mode != EditorMode::Arrangement
            || self.has_blocking_overlay()
            || self.interaction.context_menu.is_some()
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
            if self.focal_brush_pending_erases_range(track_id, range) {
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

    pub(super) fn update_focal_brush_hover(&mut self, x: f32, y: f32) -> bool {
        let next = if self.is_mark_brush_mode() && !self.focal_brush_held() {
            self.hit_test_focal_range(x, y)
        } else {
            None
        };
        if self.interaction.focal_delete.hovered != next {
            self.interaction.focal_delete.hovered = next;
            true
        } else {
            false
        }
    }

    pub(super) fn finish_focal_delete_mouse_up(&mut self) -> bool {
        std::mem::take(&mut self.interaction.focal_delete.consumed_mouse_down)
    }

    /// Lane overlays highlighting every visible mark range on `track` in its
    /// mark type's color, covering both clips and empty lane time. Lights up on
    /// hover while mark brush mode is active. Empty when track marks are hidden.
    pub(super) fn focal_lane_overlays(
        &self,
        state: &ViewState,
        track: &Track,
        viewport: Viewport,
        scale_factor: f32,
        theme: impl theme::ThemeSource,
    ) -> Vec<AnyElement> {
        let active_theme = theme.active_theme();
        if !self.interaction.focal_delete.show_marks {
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
        let brush_mode = self.is_mark_brush_mode();
        let hovered_range = if brush_mode && !self.focal_brush_held() {
            self.interaction
                .focal_delete
                .hovered
                .filter(|target| target.track == track.id())
                .map(|target| target.range)
        } else {
            None
        };
        let track_id = track.id();
        let hairline = 1.0 / scale_factor.max(1.0);
        let label_bg = theme::color_in(active_theme, theme::PaletteRole::Background);

        let mut overlays = Vec::new();
        for (index, &range) in ranges.iter().enumerate() {
            if self.focal_brush_pending_erases_range(track_id, range) {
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
            let show_left_edge = start_frame >= viewport.start;
            let show_right_edge = end_frame <= viewport_end;
            let mark_type = state.project.mark_type(range.mark_type());
            let accent = mark_type.map_or_else(
                || focal_color(active_theme),
                |mt| theme::element_colors(active_theme, mt.color()).accent,
            );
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
                .when(brush_mode, |el| el.cursor_crosshair())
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
mod tests;

#[cfg(test)]
mod unit_tests {
    use super::*;
    use hex_preferences::{RgbColor, ThemePreferences};

    #[test]
    fn focal_color_tracks_theme_secondary_color() {
        let defaults = ThemePreferences::default();
        let default_theme = theme::ActiveTheme::from_preferences(defaults);
        assert_eq!(focal_color(default_theme), defaults.secondary.packed());
        assert_eq!(
            focal_color(default_theme),
            theme::color_in(default_theme, theme::PaletteRole::Secondary)
        );

        let custom = ThemePreferences {
            secondary: RgbColor::new(0x61, 0xdf, 0xd5),
            ..defaults
        };
        let custom_theme = theme::ActiveTheme::from_preferences(custom);
        assert_eq!(focal_color(custom_theme), 0x61dfd5);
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
