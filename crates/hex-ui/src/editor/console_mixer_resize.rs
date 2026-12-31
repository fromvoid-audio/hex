//! View-owned vertical fader-section resizing, horizontal column resizing,
//! and horizontal panning/scrolling for the Console mixer and clip grid.
//!
//! Uses `hex_widgets::SplitterInput` for captured vertical fader and horizontal
//! column drag resizing; cancellation (Escape, blur, mode/window/project change)
//! restores the prior dimension. Double-clicking either divider resets to the
//! default size. No canonical project edits are emitted.
use super::{EditorMode, EditorView};
use crate::theme;
use gpui::{
    Context, Div, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Window,
    WindowId, canvas, div, prelude::*, px, rgb,
};
use hex_ui_model::console_mixer_layout::{
    DEFAULT_COLUMN_WIDTH, DEFAULT_FADER_HEIGHT, HORIZONTAL_SCROLLBAR_HEIGHT, MAX_COLUMN_WIDTH,
    MAX_FADER_HEIGHT, MIN_COLUMN_WIDTH, RESIZE_HANDLE_HEIGHT, clamp_fader_height,
    console_scroll_from_thumb_left, console_scrollbar_thumb, max_fader_height_for_body,
};
use hex_widgets::{
    SplitterAxis, SplitterEvent, SplitterGesture, SplitterHandleConfig, SplitterInput,
};

use hex_project::TrackId;
use std::collections::BTreeMap;

pub(super) const BUTTON_WIDTH: f32 = 24.;
const STEPS: [f32; 10] = [
    BUTTON_WIDTH,
    48.,
    72.,
    MIN_COLUMN_WIDTH,
    120.,
    DEFAULT_COLUMN_WIDTH,
    176.,
    204.,
    232.,
    MAX_COLUMN_WIDTH,
];

fn stepped_width(request: f32) -> f32 {
    for pair in STEPS.windows(2) {
        if request < (pair[0] + pair[1]) * 0.5 {
            return pair[0];
        }
    }
    MAX_COLUMN_WIDTH
}

pub(in crate::editor) struct State {
    fader_height: f32,
    max_fader_height: f32,
    resize: Option<Resize>,
    widths: BTreeMap<TrackId, f32>,
    width_generation: u64,
    pub(super) width_revision: u64,
    // Prefix positions in visible track order, including the final right edge.
    edges: Vec<f32>,
    edge_indices: Vec<usize>,
    edge_revision: Option<u64>,
    pressed_track: Option<TrackId>,
    column_resize: Option<ColumnResize>,
    pan: Option<HorizontalPan>,
    scrollbar_drag: Option<ScrollbarDrag>,
    viewport_width: f32,
    track_count: usize,
}

struct Resize {
    gesture: SplitterGesture,
    start_height: f32,
    generation: u64,
}

struct ColumnResize {
    gesture: SplitterGesture,
    track: TrackId,
    start_width: f32,
    start_scroll: (usize, f32),
    generation: u64,
}

struct HorizontalPan {
    start_x: f32,
    start_scroll_px: f32,
    generation: u64,
    window: WindowId,
}

struct ScrollbarDrag {
    grab_offset_x: f32,
    track_left: f32,
    track_width: f32,
    thumb_width: f32,
    generation: u64,
    window: WindowId,
}

impl Default for State {
    fn default() -> Self {
        Self {
            fader_height: DEFAULT_FADER_HEIGHT,
            max_fader_height: MAX_FADER_HEIGHT,
            resize: None,
            widths: BTreeMap::new(),
            width_generation: 0,
            width_revision: 0,
            edges: Vec::new(),
            edge_indices: Vec::new(),
            edge_revision: None,
            pressed_track: None,
            column_resize: None,
            pan: None,
            scrollbar_drag: None,
            viewport_width: 0.0,
            track_count: 0,
        }
    }
}

impl State {
    pub(super) fn is_active(&self) -> bool {
        self.resize.is_some() || self.column_resize.is_some()
    }

    pub(in crate::editor) fn pan_active(&self) -> bool {
        self.pan.is_some()
    }

    pub(super) fn update_max_height(
        &mut self,
        body_height: f32,
        header_height: f32,
        sections_above_fader: f32,
    ) {
        if body_height.is_finite() && body_height > 0.0 {
            self.max_fader_height =
                max_fader_height_for_body(body_height, header_height, sections_above_fader);
        }
    }

    pub(super) fn update_horizontal_bounds(
        &mut self,
        viewport_width: f32,
        generation: u64,
        revision: u64,
        tracks: &[hex_project::Track],
        indices: &[usize],
    ) {
        if self.width_generation != generation {
            self.width_generation = generation;
            self.widths.clear();
            self.edge_revision = None;
        }
        self.viewport_width = viewport_width.max(0.);
        self.track_count = indices.len();
        if self.edge_revision == Some(revision) && self.edge_indices == indices {
            return;
        }
        self.edges.clear();
        // Keep the common uniform layout constant-time. In mixed layouts the
        // visible order can change when a group folds, a tag filters or tracks move.
        if !self.widths.is_empty() {
            self.edge_indices.clear();
            self.edge_indices.extend_from_slice(indices);
            self.edge_revision = Some(revision);
            let mut left = 0.;
            self.edges.push(left);
            for &index in indices {
                left += tracks
                    .get(index)
                    .map_or(DEFAULT_COLUMN_WIDTH, |track| self.width(track.id()));
                self.edges.push(left);
            }
        }
    }

    fn width(&self, id: TrackId) -> f32 {
        self.widths
            .get(&id)
            .copied()
            .unwrap_or(DEFAULT_COLUMN_WIDTH)
    }

    fn set_width(&mut self, id: TrackId, width: f32) {
        if self.width(id) == width {
            return;
        }
        if width == DEFAULT_COLUMN_WIDTH {
            self.widths.remove(&id);
        } else {
            self.widths.insert(id, width);
        }
        self.edge_revision = None;
        self.width_revision = self.width_revision.wrapping_add(1);
    }

    pub(super) fn left(&self, index: usize) -> f32 {
        let index = index.min(self.track_count);
        self.edges
            .get(index)
            .copied()
            .unwrap_or(index as f32 * DEFAULT_COLUMN_WIDTH)
    }

    fn total(&self) -> f32 {
        self.left(self.track_count)
    }

    fn at(&self, x: f32) -> usize {
        if self.edges.is_empty() {
            (x / DEFAULT_COLUMN_WIDTH).floor() as usize
        } else {
            self.edges
                .partition_point(|edge| *edge <= x)
                .saturating_sub(1)
        }
    }

    fn position(&self, scroll: f32) -> (usize, f32) {
        let x = scroll.clamp(0., self.max_scroll());
        let index = self.at(x);
        (index, x - self.left(index))
    }

    fn max_scroll(&self) -> f32 {
        if self.viewport_width > 0. {
            (self.total() - self.viewport_width).max(0.)
        } else {
            0.
        }
    }

    pub(super) fn page_counts(&self, start: usize, sub: f32) -> (usize, usize) {
        if self.edges.is_empty() {
            let full = (self.viewport_width / DEFAULT_COLUMN_WIDTH).floor().max(1.) as usize;
            let painted = ((self.viewport_width + sub) / DEFAULT_COLUMN_WIDTH).ceil() as usize;
            return (
                full,
                painted
                    .max(full)
                    .min(self.track_count.saturating_sub(start).max(full)),
            );
        }
        let right = self.left(start) + sub + self.viewport_width;
        let last = self.at(right);
        let full = last.saturating_sub(start).max(1);
        let painted = (last + usize::from(self.left(last) < right)).saturating_sub(start);
        (
            full,
            painted
                .max(1)
                .min(self.track_count.saturating_sub(start).max(1)),
        )
    }

    pub(super) fn mixed(&self) -> bool {
        !self.widths.is_empty()
    }

    pub(super) fn next_page(&self, start: usize, count: usize) -> (usize, f32) {
        let next = start.saturating_add(count.max(1));
        if self.edges.is_empty() {
            (next.min(self.track_count.saturating_sub(count)), 0.)
        } else {
            self.position(self.left(next))
        }
    }

    pub(super) fn previous_page(&self, start: usize) -> usize {
        let target = (self.left(start) - self.viewport_width).max(0.);
        let first = self.at(target);
        (first + usize::from(self.left(first) < target)).min(start.saturating_sub(1))
    }

    pub(super) fn fader_height(&self) -> f32 {
        clamp_fader_height(self.fader_height, Some(self.max_fader_height))
    }

    pub(super) fn reset_default(&mut self) {
        self.fader_height = DEFAULT_FADER_HEIGHT;
    }
}

impl EditorView {
    pub(super) fn console_mixer_fader_height(&self) -> f32 {
        self.session_grid.mixer_resize.fader_height()
    }

    pub(in crate::editor) fn console_column_width(&self) -> f32 {
        DEFAULT_COLUMN_WIDTH
    }

    pub(super) fn console_track_width(&self, id: TrackId) -> f32 {
        self.session_grid.mixer_resize.width(id)
    }

    pub(in crate::editor) fn console_viewport_width(&self) -> f32 {
        self.session_grid.mixer_resize.viewport_width
    }

    pub(in crate::editor) fn console_max_scroll_px(&self) -> f32 {
        self.session_grid.mixer_resize.max_scroll()
    }

    pub(in crate::editor) fn console_scroll_px(&self) -> f32 {
        let layout = &self.session_grid.mixer_resize;
        (layout.left(self.session_grid.track_start) + self.session_grid.scroll_sub_px)
            .clamp(0., layout.max_scroll())
    }

    pub(in crate::editor) fn set_console_scroll_px(
        &mut self,
        scroll_px: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        if !scroll_px.is_finite() {
            return false;
        }
        let (next_start, next_sub) = self.session_grid.mixer_resize.position(scroll_px);
        if next_start == self.session_grid.track_start
            && (next_sub - self.session_grid.scroll_sub_px).abs() < 0.01
        {
            return false;
        }
        self.session_grid.track_start = next_start;
        self.session_grid.scroll_sub_px = next_sub;
        cx.notify();
        true
    }

    pub(in crate::editor) fn scroll_console_horizontal_by(
        &mut self,
        delta_px: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        if !delta_px.is_finite() || delta_px == 0.0 {
            return false;
        }
        if self.has_blocking_overlay()
            || self.track_reorder_active()
            || !self.track_view_change_available(cx)
        {
            return false;
        }
        let max_scroll = self.console_max_scroll_px();
        if max_scroll <= 0.5 {
            return false;
        }
        let current = self.console_scroll_px();
        self.set_console_scroll_px(current + delta_px, cx)
    }

    pub(in crate::editor) fn begin_console_horizontal_pan(
        &mut self,
        x: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.mode != EditorMode::Session
            || !x.is_finite()
            || self.has_blocking_overlay()
            || self.track_reorder_active()
            || !self.track_view_change_available(cx)
            || self.console_max_scroll_px() <= 0.5
        {
            return false;
        }
        self.session_grid.mixer_resize.scrollbar_drag = None;
        self.session_grid.mixer_resize.pan = Some(HorizontalPan {
            start_x: x,
            start_scroll_px: self.console_scroll_px(),
            generation: self.project_generation,
            window: window.window_handle().window_id(),
        });
        cx.notify();
        true
    }

    pub(in crate::editor) fn update_console_horizontal_pan(
        &mut self,
        x: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pan) = self.session_grid.mixer_resize.pan.as_ref() else {
            return false;
        };
        if !x.is_finite()
            || pan.generation != self.project_generation
            || pan.window != window.window_handle().window_id()
            || self.mode != EditorMode::Session
        {
            self.session_grid.mixer_resize.pan = None;
            cx.notify();
            return false;
        }
        let target = pan.start_scroll_px - (x - pan.start_x);
        self.set_console_scroll_px(target, cx);
        true
    }

    pub(in crate::editor) fn finish_console_horizontal_pan(
        &mut self,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.session_grid.mixer_resize.pan.take().is_some() {
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(super) fn cancel_console_mixer_resize(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        if let Some(resize) = self.session_grid.mixer_resize.resize.take() {
            self.session_grid.mixer_resize.fader_height = resize.start_height;
            changed = true;
        }
        if let Some(resize) = self.session_grid.mixer_resize.column_resize.take() {
            if resize.generation == self.project_generation {
                self.session_grid
                    .mixer_resize
                    .set_width(resize.track, resize.start_width);
                (
                    self.session_grid.track_start,
                    self.session_grid.scroll_sub_px,
                ) = resize.start_scroll;
            }
            changed = true;
        }
        if self.session_grid.mixer_resize.pan.take().is_some() {
            changed = true;
        }
        if self
            .session_grid
            .mixer_resize
            .scrollbar_drag
            .take()
            .is_some()
        {
            changed = true;
        }
        if changed {
            cx.notify();
        }
        changed
    }

    pub(super) fn reconcile_console_mixer_resize(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let window_id = window.window_handle().window_id();
        let invalid_vertical =
            self.session_grid
                .mixer_resize
                .resize
                .as_ref()
                .is_some_and(|resize| {
                    resize.generation != self.project_generation
                        || !resize.gesture.matches_window(window)
                        || self.mode != EditorMode::Session
                        || !self.focus.is_focused(window)
                });
        let invalid_column = self
            .session_grid
            .mixer_resize
            .column_resize
            .as_ref()
            .is_some_and(|resize| {
                resize.generation != self.project_generation
                    || !resize.gesture.matches_window(window)
                    || self.mode != EditorMode::Session
                    || !self.focus.is_focused(window)
            });
        let invalid_pan = self
            .session_grid
            .mixer_resize
            .pan
            .as_ref()
            .is_some_and(|pan| {
                pan.generation != self.project_generation
                    || pan.window != window_id
                    || self.mode != EditorMode::Session
            });
        let invalid_scrollbar = self
            .session_grid
            .mixer_resize
            .scrollbar_drag
            .as_ref()
            .is_some_and(|drag| {
                drag.generation != self.project_generation
                    || drag.window != window_id
                    || self.mode != EditorMode::Session
            });
        if invalid_vertical || invalid_column || invalid_pan || invalid_scrollbar {
            self.cancel_console_mixer_resize(cx);
        }
    }

    fn resize_console_mixer(
        &mut self,
        delta: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.reconcile_console_mixer_resize(window, cx);
        let Some(resize) = self.session_grid.mixer_resize.resize.as_ref() else {
            return false;
        };
        if !delta.is_finite() {
            return self.cancel_console_mixer_resize(cx);
        }
        // Dragging upward produces a negative vertical delta and grows the faders.
        let requested = resize.start_height - delta;
        if !requested.is_finite() {
            return self.cancel_console_mixer_resize(cx);
        }
        self.session_grid.mixer_resize.fader_height = clamp_fader_height(
            requested,
            Some(self.session_grid.mixer_resize.max_fader_height),
        );
        cx.notify();
        true
    }

    pub(in crate::editor) fn clamp_console_horizontal_scroll(&mut self) {
        let layout = &self.session_grid.mixer_resize;
        if layout.mixed() || self.session_grid.scroll_sub_px > 0. {
            (
                self.session_grid.track_start,
                self.session_grid.scroll_sub_px,
            ) = layout.position(self.console_scroll_px());
        }
    }

    fn resize_console_columns(
        &mut self,
        delta: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.reconcile_console_mixer_resize(window, cx);
        let Some(resize) = self.session_grid.mixer_resize.column_resize.as_ref() else {
            return false;
        };
        if !delta.is_finite() {
            return self.cancel_console_mixer_resize(cx);
        }
        let requested = resize.start_width + delta;
        if !requested.is_finite() {
            return self.cancel_console_mixer_resize(cx);
        }
        let track = resize.track;
        self.session_grid
            .mixer_resize
            .set_width(track, stepped_width(requested));
        cx.notify();
        true
    }

    pub(super) fn console_mixer_splitter_input(&self, cx: &Context<Self>) -> SplitterInput<Self> {
        SplitterInput::new(
            cx.entity(),
            |view| {
                view.session_grid
                    .mixer_resize
                    .resize
                    .as_ref()
                    .map(|resize| resize.gesture)
            },
            Self::console_mixer_splitter_event,
        )
    }

    pub(super) fn console_column_splitter_input(&self, cx: &Context<Self>) -> SplitterInput<Self> {
        SplitterInput::new(
            cx.entity(),
            |view| {
                view.session_grid
                    .mixer_resize
                    .column_resize
                    .as_ref()
                    .map(|resize| resize.gesture)
            },
            Self::console_column_splitter_event,
        )
    }

    pub(super) fn console_mixer_splitter_event(
        &mut self,
        event: SplitterEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match event {
            SplitterEvent::Begin(gesture) => {
                if self.mode != EditorMode::Session {
                    return false;
                }
                self.cancel_clip_detail_resize(cx);
                self.cancel_project_spectrum_resize(cx);
                self.session_grid.mixer_resize.column_resize = None;
                window.focus(&self.focus);
                let start_height = self.console_mixer_fader_height();
                self.session_grid.mixer_resize.resize = Some(Resize {
                    gesture,
                    start_height,
                    generation: self.project_generation,
                });
                cx.notify();
                true
            }
            SplitterEvent::Change(delta) | SplitterEvent::Commit(delta) => {
                if self.session_grid.mixer_resize.resize.is_none() {
                    return false;
                }
                self.resize_console_mixer(delta, window, cx);
                if matches!(event, SplitterEvent::Commit(_)) {
                    self.session_grid.mixer_resize.resize = None;
                    cx.notify();
                }
                true
            }
            SplitterEvent::Cancel(_) => self.cancel_console_mixer_resize(cx),
        }
    }

    pub(super) fn console_column_splitter_event(
        &mut self,
        event: SplitterEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match event {
            SplitterEvent::Begin(gesture) => {
                if self.mode != EditorMode::Session || self.track_reorder_active() {
                    return false;
                }
                self.cancel_clip_detail_resize(cx);
                self.cancel_project_spectrum_resize(cx);
                self.session_grid.mixer_resize.resize = None;
                self.session_grid.mixer_resize.pan = None;
                self.session_grid.mixer_resize.scrollbar_drag = None;
                window.focus(&self.focus);
                let Some(track) = self.session_grid.mixer_resize.pressed_track.take() else {
                    return false;
                };
                let start_width = self.console_track_width(track);
                self.session_grid.mixer_resize.column_resize = Some(ColumnResize {
                    gesture,
                    track,
                    start_width,
                    start_scroll: (
                        self.session_grid.track_start,
                        self.session_grid.scroll_sub_px,
                    ),
                    generation: self.project_generation,
                });
                cx.notify();
                true
            }
            SplitterEvent::Change(delta) | SplitterEvent::Commit(delta) => {
                if self.session_grid.mixer_resize.column_resize.is_none() {
                    return false;
                }
                self.resize_console_columns(delta, window, cx);
                if matches!(event, SplitterEvent::Commit(_)) {
                    self.session_grid.mixer_resize.column_resize = None;
                    cx.notify();
                }
                true
            }
            SplitterEvent::Cancel(_) => self.cancel_console_mixer_resize(cx),
        }
    }

    pub(in crate::editor) fn console_column_resize_handle(
        &self,
        track: TrackId,
        selector: String,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let active = self
            .session_grid
            .mixer_resize
            .column_resize
            .as_ref()
            .is_some_and(|r| r.track == track);
        let highlight = theme::color_in(active_theme, theme::PaletteRole::Primary);
        let config = SplitterHandleConfig::new(
            SplitterAxis::Horizontal,
            6.0,
            theme::color_in(active_theme, theme::PaletteRole::Background),
        )
        .unwrap_or_else(|| {
            SplitterHandleConfig::thin(
                SplitterAxis::Horizontal,
                theme::color_in(active_theme, theme::PaletteRole::Border),
            )
        });
        let hover_group = gpui::SharedString::from(selector.clone());
        self.console_column_splitter_input(cx)
            .handle(hover_group.clone(), config)
            .debug_selector(move || selector.clone())
            .group(hover_group.clone())
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(6.0))
            .bg(gpui::transparent_black())
            .flex()
            .justify_end()
            .tooltip(|_, cx| {
                cx.new(|_| super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text(
                        "drag to resize this track in steps · double-click to reset",
                    ),
                })
                .into()
            })
            // The child identifies the divider before the press bubbles to
            // the shared splitter, which owns pointer capture and cancellation.
            .child(div().absolute().inset_0().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                    let layout = &mut view.session_grid.mixer_resize;
                    if event.click_count >= 2 {
                        cx.stop_propagation();
                        layout.pressed_track = None;
                        layout.set_width(track, DEFAULT_COLUMN_WIDTH);
                        cx.notify();
                    } else {
                        layout.pressed_track = Some(track);
                    }
                }),
            ))
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(2.0))
                    .h_full()
                    .bg(rgb(highlight))
                    .opacity(if active { 0.85 } else { 0.0 })
                    .group_hover(hover_group, |style| style.opacity(0.65)),
            )
    }

    pub(in crate::editor) fn console_horizontal_scrollbar(
        &self,
        return_width: f32,
        main_width: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let max_scroll = self.console_max_scroll_px();
        let track_width = self.session_grid.mixer_resize.viewport_width;
        let total_width = self.session_grid.mixer_resize.total();
        let scroll_px = self.console_scroll_px();
        let (thumb_left, thumb_width) =
            console_scrollbar_thumb(scroll_px, max_scroll, total_width, track_width)?;
        let active_theme = theme::ActiveTheme::get(cx);
        let surface = theme::color_in(active_theme, theme::PaletteRole::Surface);
        let border = theme::color_in(active_theme, theme::PaletteRole::Border);
        let dragging = self.session_grid.mixer_resize.scrollbar_drag.is_some();
        let thumb_color = theme::scrollbar_thumb_color(active_theme, dragging);
        let entity = cx.entity();
        let track = div()
            .id("console-horizontal-scrollbar")
            .debug_selector(|| "console-horizontal-scrollbar".to_owned())
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(rgb(surface))
            .cursor_pointer()
            .child(
                div()
                    .debug_selector(|| "console-horizontal-scrollbar-thumb".to_owned())
                    .absolute()
                    .top(px(2.0))
                    .bottom(px(2.0))
                    .left(px(thumb_left))
                    .w(px(thumb_width))
                    .rounded(px(3.0))
                    .bg(rgb(thumb_color)),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let entity = entity.clone();
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                            if !phase.capture()
                                || event.button != MouseButton::Left
                                || !bounds.contains(&event.position)
                            {
                                return;
                            }
                            let track_left = f32::from(bounds.origin.x);
                            let measured_width = f32::from(bounds.size.width).max(1.0);
                            let click_x = f32::from(event.position.x) - track_left;
                            let handled = entity.update(cx, |view, cx| {
                                if view.mode != EditorMode::Session
                                    || view.has_blocking_overlay()
                                    || !view.track_view_change_available(cx)
                                {
                                    return false;
                                }
                                let max_scroll = view.console_max_scroll_px();
                                let total = view.session_grid.mixer_resize.total();
                                let Some((cur_left, cur_width)) = console_scrollbar_thumb(
                                    view.console_scroll_px(),
                                    max_scroll,
                                    total,
                                    measured_width,
                                ) else {
                                    return false;
                                };
                                let hit_thumb =
                                    click_x >= cur_left && click_x <= cur_left + cur_width;
                                let grab_offset = if hit_thumb {
                                    click_x - cur_left
                                } else {
                                    let target_left = (click_x - cur_width * 0.5)
                                        .clamp(0.0, (measured_width - cur_width).max(0.0));
                                    let target_scroll = console_scroll_from_thumb_left(
                                        target_left,
                                        cur_width,
                                        measured_width,
                                        max_scroll,
                                    );
                                    view.set_console_scroll_px(target_scroll, cx);
                                    cur_width * 0.5
                                };
                                view.session_grid.mixer_resize.scrollbar_drag =
                                    Some(ScrollbarDrag {
                                        grab_offset_x: grab_offset,
                                        track_left,
                                        track_width: measured_width,
                                        thumb_width: cur_width,
                                        generation: view.project_generation,
                                        window: window.window_handle().window_id(),
                                    });
                                cx.notify();
                                true
                            });
                            if handled {
                                cx.stop_propagation();
                            }
                        });
                    },
                )
                .absolute()
                .inset_0(),
            );
        let main_spacer = div()
            .w(px(main_width))
            .h_full()
            .flex_shrink_0()
            .border_l_1()
            .border_color(rgb(border))
            .bg(rgb(surface));
        Some(
            div()
                .w_full()
                .h(px(HORIZONTAL_SCROLLBAR_HEIGHT))
                .flex_shrink_0()
                .border_t_1()
                .border_color(rgb(border))
                .bg(rgb(surface))
                .child(super::console_columns::pinned_row(
                    track,
                    return_width,
                    main_spacer,
                    HORIZONTAL_SCROLLBAR_HEIGHT,
                )),
        )
    }

    pub(super) fn console_mixer_resize_handle(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let active = self.session_grid.mixer_resize.resize.is_some();
        let border = theme::color_in(active_theme, theme::PaletteRole::Border);
        let grip = if active {
            theme::color_in(active_theme, theme::PaletteRole::Primary)
        } else {
            theme::color_in(active_theme, theme::PaletteRole::Muted)
        };
        let config = SplitterHandleConfig::new(
            SplitterAxis::Vertical,
            RESIZE_HANDLE_HEIGHT,
            theme::color_in(active_theme, theme::PaletteRole::Background),
        )
        .unwrap_or_else(|| SplitterHandleConfig::thin(SplitterAxis::Vertical, border));
        self.console_mixer_splitter_input(cx)
            .handle(id.into(), config)
            .border_t_1()
            .border_b_1()
            .border_color(rgb(border))
            .flex()
            .items_center()
            .justify_center()
            .hover(move |style| {
                style.bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Raised,
                )))
            })
            .tooltip(|_, cx| {
                cx.new(|_| super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text("drag to resize faders · double-click to reset"),
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    if event.click_count >= 2 {
                        cx.stop_propagation();
                        view.session_grid.mixer_resize.resize = None;
                        view.session_grid.mixer_resize.reset_default();
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .w(px(36.0))
                    .h(px(1.5))
                    .rounded(px(1.0))
                    .bg(rgb(grip))
                    .opacity(if active { 1.0 } else { 0.55 }),
            )
    }

    pub(super) fn console_mixer_pointer_events(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let entity = cx.entity();
        div()
            .absolute()
            .inset_0()
            .child(self.console_mixer_splitter_input(cx).pointer_layer())
            .child(self.console_column_splitter_input(cx).pointer_layer())
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        let move_entity = entity.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if !phase.capture()
                                || move_entity
                                    .read(cx)
                                    .session_grid
                                    .mixer_resize
                                    .scrollbar_drag
                                    .is_none()
                            {
                                return;
                            }
                            let handled = move_entity.update(cx, |view, cx| {
                                let Some(drag) =
                                    view.session_grid.mixer_resize.scrollbar_drag.as_ref()
                                else {
                                    return false;
                                };
                                if event.pressed_button != Some(MouseButton::Left)
                                    || drag.generation != view.project_generation
                                    || drag.window != window.window_handle().window_id()
                                    || view.mode != EditorMode::Session
                                {
                                    view.session_grid.mixer_resize.scrollbar_drag = None;
                                    cx.notify();
                                    return false;
                                }
                                let thumb_left = f32::from(event.position.x)
                                    - drag.track_left
                                    - drag.grab_offset_x;
                                let target = console_scroll_from_thumb_left(
                                    thumb_left,
                                    drag.thumb_width,
                                    drag.track_width,
                                    view.console_max_scroll_px(),
                                );
                                view.set_console_scroll_px(target, cx);
                                true
                            });
                            if handled {
                                cx.stop_propagation();
                            }
                        });
                        let up_entity = entity.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if !phase.capture()
                                || event.button != MouseButton::Left
                                || up_entity
                                    .read(cx)
                                    .session_grid
                                    .mixer_resize
                                    .scrollbar_drag
                                    .is_none()
                            {
                                return;
                            }
                            let finished = up_entity.update(cx, |view, cx| {
                                if view
                                    .session_grid
                                    .mixer_resize
                                    .scrollbar_drag
                                    .take()
                                    .is_some()
                                {
                                    cx.notify();
                                    true
                                } else {
                                    false
                                }
                            });
                            if finished {
                                cx.stop_propagation();
                            }
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn launcher_track_widths_snap_and_scroll_across_mixed_edges() {
        for width in STEPS {
            assert_eq!(stepped_width(width - 5.), width);
            assert_eq!(stepped_width(width + 5.), width);
        }
        let layout = State {
            edges: vec![0., 24., 172., 244., 504.],
            track_count: 4,
            viewport_width: 180.,
            ..Default::default()
        };
        assert_eq!(layout.position(24.), (1, 0.));
        assert_eq!(layout.position(200.), (2, 28.));
        assert_eq!(layout.position(600.), (3, 80.));
        assert_eq!(layout.page_counts(0, 0.), (2, 3));
        assert_eq!(layout.previous_page(3), 2);
    }
}
