//! Isolated playhead, edit-cursor, device overlay, and focal-header subviews.
use super::*;

/// Isolated Arrangement playhead overlay (`arrangement-playback-layer`).
pub(in crate::editor) struct ArrangementPlayheadView {
    position: Option<u64>,
    color: u32,
    slots: Rc<RefCell<PlaybackOverlaySlots>>,
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) render_count: usize,
}

impl ArrangementPlayheadView {
    pub(super) fn new(
        slots: Rc<RefCell<PlaybackOverlaySlots>>,
        theme: impl theme::ThemeSource,
    ) -> Self {
        Self {
            position: None,
            color: theme::color_in(theme, theme::PaletteRole::Text),
            slots,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    pub(super) fn sync(&mut self, position: Option<u64>, color: u32) -> bool {
        if self.position == position && self.color == color {
            return false;
        }
        self.position = position;
        self.color = color;
        true
    }
}

impl Render for ArrangementPlayheadView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let slots = Rc::clone(&self.slots);
        let position = self.position;
        let color = self.color;
        div()
            .debug_selector(|| "arrangement-playback-layer".into())
            .absolute()
            .inset_0()
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        let Some(frame) = position else {
                            return;
                        };
                        let Some(slot) = slots
                            .try_borrow()
                            .ok()
                            .and_then(|slots| slots.arrangement_playhead())
                        else {
                            return;
                        };
                        let width = slot.body.width - slot.header_width;
                        let height = slot.main_top - slot.body.top;
                        if !width.is_finite()
                            || !height.is_finite()
                            || width <= 0.0
                            || height <= 0.0
                        {
                            return;
                        }
                        let Some(fraction) = slot.viewport.fraction(frame) else {
                            return;
                        };
                        let bounds = Bounds::new(
                            point(
                                px(slot.body.left + width * fraction.clamp(0.0, 1.0)),
                                px(slot.body.top),
                            ),
                            size(px(1.0), px(height)),
                        );
                        window.paint_quad(gpui::fill(bounds, rgb(color)));
                    },
                )
                .absolute()
                .inset_0(),
            )
    }
}

/// Isolated Piano Roll playhead overlay.
pub(in crate::editor) struct PianoRollPlayheadView {
    playhead_beat: Option<u64>,
    color: u32,
    slots: Rc<RefCell<PlaybackOverlaySlots>>,
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) render_count: usize,
}

impl PianoRollPlayheadView {
    pub(super) fn new(
        slots: Rc<RefCell<PlaybackOverlaySlots>>,
        theme: impl theme::ThemeSource,
    ) -> Self {
        Self {
            playhead_beat: None,
            color: theme::color_in(theme, theme::PaletteRole::Secondary),
            slots,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    pub(super) fn sync(&mut self, playhead_beat: Option<u64>, color: u32) -> bool {
        if self.playhead_beat == playhead_beat && self.color == color {
            return false;
        }
        self.playhead_beat = playhead_beat;
        self.color = color;
        true
    }
}

impl Render for PianoRollPlayheadView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let slots = Rc::clone(&self.slots);
        let playhead_beat = self.playhead_beat;
        let color = self.color;
        div()
            .debug_selector(|| "piano-roll-playback-layer".into())
            .absolute()
            .inset_0()
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        let Some(playhead) = playhead_beat.map(i128::from) else {
                            return;
                        };
                        let Some(slot) = slots
                            .try_borrow()
                            .ok()
                            .and_then(|slots| slots.piano_roll_playhead)
                        else {
                            return;
                        };
                        let width = f32::from(slot.bounds.size.width);
                        let height = f32::from(slot.bounds.size.height);
                        if !width.is_finite()
                            || !height.is_finite()
                            || width <= 0.0
                            || height <= 0.0
                            || slot.raw_span == 0
                        {
                            return;
                        }
                        if playhead < slot.beat_start
                            || playhead >= slot.beat_start.saturating_add(i128::from(slot.raw_span))
                        {
                            return;
                        }
                        let x = ((playhead - slot.beat_start) as f64 / slot.raw_span as f64) as f32
                            * width;
                        let line = Bounds::new(
                            point(slot.bounds.origin.x + px(x), slot.bounds.origin.y),
                            size(px(1.0), px(height)),
                        );
                        window.with_content_mask(
                            Some(ContentMask {
                                bounds: slot.clip_mask,
                            }),
                            |window| {
                                window.paint_quad(gpui::fill(line, rgb(color)));
                            },
                        );
                    },
                )
                .absolute()
                .inset_0(),
            )
    }
}

/// Isolated audio clip detail playhead overlay (Arrangement Events/Source + Session Audio).
pub(in crate::editor) struct AudioDetailPlayheadView {
    fraction: Option<f32>,
    slots: Rc<RefCell<PlaybackOverlaySlots>>,
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) render_count: usize,
}

impl AudioDetailPlayheadView {
    pub(super) fn new(slots: Rc<RefCell<PlaybackOverlaySlots>>) -> Self {
        Self {
            fraction: None,
            slots,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    pub(super) fn sync(&mut self, fraction: Option<f32>) -> bool {
        if self.fraction.map(f32::to_bits) == fraction.map(f32::to_bits) {
            return false;
        }
        self.fraction = fraction;
        true
    }
}

impl Render for AudioDetailPlayheadView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let mut container = div()
            .debug_selector(|| "audio-detail-playback-layer".into())
            .absolute()
            .inset_0();
        let Some(fraction) = self.fraction.filter(|f| f.is_finite()) else {
            return container;
        };
        let Some(slot) = self
            .slots
            .try_borrow()
            .ok()
            .and_then(|slots| slots.audio_detail_playhead)
        else {
            return container;
        };
        let width = f32::from(slot.bounds.size.width);
        let height = f32::from(slot.bounds.size.height);
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return container;
        }
        let clamped = fraction.clamp(0.0, 1.0);
        let x = if slot.clamp_right_edge && clamped == 1.0 {
            (width - 1.0).max(0.0)
        } else {
            width * clamped
        };
        let selector = slot.selector;
        container = container.child(
            div()
                .absolute()
                .left(slot.clip_mask.origin.x)
                .top(slot.clip_mask.origin.y)
                .w(slot.clip_mask.size.width)
                .h(slot.clip_mask.size.height)
                .overflow_hidden()
                .child(
                    div()
                        .debug_selector(move || selector.into())
                        .absolute()
                        .left(slot.bounds.origin.x - slot.clip_mask.origin.x + px(x))
                        .top(slot.bounds.origin.y - slot.clip_mask.origin.y)
                        .w(px(1.0))
                        .h(px(height))
                        .bg(rgb(slot.color)),
                ),
        );
        container
    }
}

/// Isolated Arrangement edit-cursor pulse line and locked play-start marker
/// overlay (`arrangement-edit-cursor-layer`). Pulsing updates only this sibling
/// entity so `EditorView::render` stays cached and idle `PollCadence` sleeps.
pub(in crate::editor) struct ArrangementEditCursorView {
    cursor_color: u32,
    locked_color: u32,
    slots: Rc<RefCell<PlaybackOverlaySlots>>,
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) render_count: usize,
}

impl ArrangementEditCursorView {
    pub(super) fn new(
        slots: Rc<RefCell<PlaybackOverlaySlots>>,
        theme: impl theme::ThemeSource,
    ) -> Self {
        let active_theme = theme.active_theme();
        Self {
            cursor_color: active_theme.color(theme::PaletteRole::Text),
            locked_color: theme::locked_time_position_marker_color(active_theme, 0.0),
            slots,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    pub(super) fn sync(&mut self, cursor_color: u32, locked_color: u32) -> bool {
        if self.cursor_color == cursor_color && self.locked_color == locked_color {
            return false;
        }
        self.cursor_color = cursor_color;
        self.locked_color = locked_color;
        true
    }
}

impl Render for ArrangementEditCursorView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let Ok(slots) = self.slots.try_borrow() else {
            return div().absolute().inset_0();
        };
        let mut container = div()
            .debug_selector(|| "arrangement-edit-cursor-layer".into())
            .absolute()
            .inset_0();
        let cursor_color = self.cursor_color;
        for slot in &slots.edit_cursor_lines {
            let clip = slot.clip_mask;
            let bounds = slot.bounds;
            let clip_left = clip.left().max(bounds.left());
            let clip_top = clip.top().max(bounds.top());
            let clip_right = clip.right().min(bounds.right());
            let clip_bottom = clip.bottom().min(bounds.bottom());
            if clip_right <= clip_left || clip_bottom <= clip_top {
                continue;
            }
            let selector = slot.selector.clone();
            container = container.child(
                div()
                    .debug_selector(move || selector.clone())
                    .absolute()
                    .left(clip_left)
                    .top(clip_top)
                    .w(clip_right - clip_left)
                    .h(clip_bottom - clip_top)
                    .bg(rgb(cursor_color)),
            );
        }
        let locked_color = self.locked_color;
        for slot in &slots.locked_markers {
            let clip = slot.clip_mask;
            let bounds = slot.bounds;
            if bounds.bottom() <= clip.top()
                || bounds.top() >= clip.bottom()
                || bounds.right() <= clip.left()
                || bounds.left() >= clip.right()
            {
                continue;
            }
            let edge = slot.edge;
            let selector = match edge {
                hex_widgets::TimeMarkerEdge::Top => "locked-play-start-top",
                hex_widgets::TimeMarkerEdge::Bottom => "locked-play-start-bottom",
            };
            container = container.child(
                div()
                    .debug_selector(move || selector.into())
                    .absolute()
                    .left(bounds.origin.x)
                    .top(bounds.origin.y)
                    .w(bounds.size.width)
                    .h(bounds.size.height)
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |paint_bounds, _, window, _| {
                                window.with_content_mask(
                                    Some(ContentMask { bounds: clip }),
                                    |window| {
                                        let (base, apex) = match edge {
                                            hex_widgets::TimeMarkerEdge::Top => {
                                                (paint_bounds.top(), paint_bounds.bottom())
                                            }
                                            hex_widgets::TimeMarkerEdge::Bottom => {
                                                (paint_bounds.bottom(), paint_bounds.top())
                                            }
                                        };
                                        let tip =
                                            paint_bounds.left() + paint_bounds.size.width * 0.5;
                                        let mut path = gpui::PathBuilder::fill();
                                        path.move_to(point(paint_bounds.left(), base));
                                        path.line_to(point(paint_bounds.right(), base));
                                        path.line_to(point(tip, apex));
                                        path.close();
                                        if let Ok(path) = path.build() {
                                            window.paint_path(path, rgb(locked_color));
                                        }
                                    },
                                );
                            },
                        )
                        .size_full(),
                    ),
            );
        }
        container
    }
}

/// Sibling host for live device-panel entities (`ResponseGraph` spectrum views,
/// `CompressorDisplayView` live meters/curve/activity displays, and
/// `DeviceMeterView` hover-decay meters) so 60–120 Hz entity notifications
/// never mark ancestor `EditorView` dirty in GPUI's view tree.
pub(in crate::editor) struct DeviceOverlaysView {
    editor: WeakEntity<EditorView>,
    slots: Rc<RefCell<PlaybackOverlaySlots>>,
    focus: gpui::FocusHandle,
}

impl DeviceOverlaysView {
    pub(super) fn new(
        editor: WeakEntity<EditorView>,
        slots: Rc<RefCell<PlaybackOverlaySlots>>,
        focus: gpui::FocusHandle,
    ) -> Self {
        Self {
            editor,
            slots,
            focus,
        }
    }
}

impl Render for DeviceOverlaysView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let editor = self.editor.clone();
        // Track a non-tab-stop container focus handle so EditorView recognizes
        // focused sibling ResponseGraphs as mounted editor surfaces and routes
        // Spacebar transport toggles, `\` track-mute toggles, `s`/`shift+s`
        // track-solo toggles, and A/B comparison shortcuts cleanly.
        let mut container = div()
            .absolute()
            .inset_0()
            .track_focus(&self.focus)
            .capture_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
                let handled = editor
                    .update(cx, |view, cx| {
                        view.handle_space_key_down(event, window, cx)
                            || view.handle_mute_key_down(event, window, cx)
                            || view.handle_solo_key_down(event, window, cx)
                            || view.handle_device_comparison_key_down(event, window, cx)
                    })
                    .unwrap_or(false);
                if handled {
                    cx.stop_propagation();
                }
            });
        let Ok(slots) = self.slots.try_borrow() else {
            return container;
        };
        for slot in &slots.device_overlays {
            container = container.child(
                div()
                    .absolute()
                    .left(slot.clip_mask.origin.x)
                    .top(slot.clip_mask.origin.y)
                    .w(slot.clip_mask.size.width)
                    .h(slot.clip_mask.size.height)
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .left(slot.bounds.origin.x - slot.clip_mask.origin.x)
                            .top(slot.bounds.origin.y - slot.clip_mask.origin.y)
                            .w(slot.bounds.size.width)
                            .h(slot.bounds.size.height)
                            .child(slot.view.clone()),
                    ),
            );
        }
        container
    }
}

/// Isolated 60 Hz focal-track header spotlight overlay (`focal-headers-layer`).
/// Highlights track headers in the color of each track's active mark at the
/// current playhead or play mark.
pub(in crate::editor) struct FocalHeadersView {
    active: std::collections::BTreeMap<TrackId, u32>,
    slots: Rc<RefCell<PlaybackOverlaySlots>>,
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) render_count: usize,
}

impl FocalHeadersView {
    pub(super) fn new(slots: Rc<RefCell<PlaybackOverlaySlots>>) -> Self {
        Self {
            active: std::collections::BTreeMap::new(),
            slots,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    pub(in crate::editor) fn clear(&mut self) -> bool {
        if self.active.is_empty() {
            return false;
        }
        self.active.clear();
        true
    }

    pub(in crate::editor) fn sync_entries(
        &mut self,
        entries: impl IntoIterator<Item = (TrackId, u32)> + Clone,
    ) -> bool {
        let mut count = 0usize;
        let mut identical = true;
        for (track_id, accent) in entries.clone() {
            count += 1;
            if self.active.get(&track_id).copied() != Some(accent) {
                identical = false;
                break;
            }
        }
        if identical && count == self.active.len() {
            return false;
        }
        self.active.clear();
        self.active.extend(entries);
        true
    }
}

impl Render for FocalHeadersView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let mut container = div()
            .debug_selector(|| "focal-headers-layer".into())
            .absolute()
            .inset_0();
        if self.active.is_empty() {
            return container;
        }
        let Ok(slots) = self.slots.try_borrow() else {
            return container;
        };
        for slot in &slots.focal_headers {
            let Some(&accent) = self.active.get(&slot.track_id) else {
                continue;
            };
            let clip = slot.clip_mask;
            let bounds = slot.bounds;
            let clip_left = clip.left().max(bounds.left());
            let clip_top = clip.top().max(bounds.top());
            let clip_right = clip.right().min(bounds.right());
            let clip_bottom = clip.bottom().min(bounds.bottom());
            if clip_right <= clip_left || clip_bottom <= clip_top {
                continue;
            }
            container = container.child(
                div()
                    .absolute()
                    .left(clip_left)
                    .top(clip_top)
                    .w(clip_right - clip_left)
                    .h(clip_bottom - clip_top)
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .left(bounds.origin.x - clip_left)
                            .top(bounds.origin.y - clip_top)
                            .w(bounds.size.width)
                            .h(bounds.size.height)
                            .children([crate::editor::focal_points::build_header_focal_overlay(
                                slot.track_id,
                                accent,
                            )]),
                    ),
            );
        }
        container
    }
}
