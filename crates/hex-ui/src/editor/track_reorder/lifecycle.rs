//! Track reorder gesture updates, finish/autoscroll ticks, drop indicator paint, and receipts.
use super::*;

impl EditorView {
    pub(super) fn update_track_reorder(&mut self, position: gpui::Point<gpui::Pixels>) -> bool {
        let Some(mut g) = self.tracks.reorder.gesture.take() else {
            return false;
        };
        let pointer = (f32::from(position.x), f32::from(position.y));
        if !pointer.0.is_finite() || !pointer.1.is_finite() || !self.track_reorder_current(&g) {
            return true;
        }
        g.pointer = pointer;
        g.moved |= g.crosses_threshold(pointer);
        if g.pending_page.is_some() {
            g.destination = None;
            self.tracks.reorder.gesture = Some(g);
            return true;
        }
        g.destination = g
            .moved
            .then(|| {
                if let Some(layout) = &g.console {
                    self.console_reorder_destination(g.pointer, &g.source_rows, layout)
                } else {
                    self.track_reorder_destination(g.pointer, &g.source_rows)
                }
            })
            .flatten();
        self.tracks.reorder.gesture = Some(g);
        true
    }
    pub(super) fn track_gap_witness(&self, g: &Gesture) -> Option<PaintedGap> {
        let scroll = if g.console.is_some() {
            (0, 0.0)
        } else {
            let top = self.tracks.scroll.list.logical_scroll_top();
            (top.item_ix, f32::from(top.offset_in_item))
        };
        if g.console.is_some() && self.tracks.reorder.console_layout != g.console {
            return None;
        }
        Some(PaintedGap {
            generation: g.generation,
            revision: g.revision,
            track: g.track,
            destination: g.destination?,
            scroll,
            console: g.console.clone(),
        })
    }
    pub(in crate::editor) fn track_reorder_painted(&mut self) {
        self.tracks.reorder.painted_gap = self
            .tracks
            .reorder
            .gesture
            .as_ref()
            .and_then(|g| self.track_gap_witness(g));
    }
    pub(in crate::editor) fn sidechain_drag(&self) -> Option<(TrackId, gpui::Point<gpui::Pixels>)> {
        let drag = self
            .tracks
            .reorder
            .gesture
            .as_ref()
            .filter(|drag| drag.moved)?;
        Some((
            drag.track,
            gpui::point(px(drag.pointer.0), px(drag.pointer.1)),
        ))
    }

    pub(super) fn finish_track_reorder(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        let was_captured = self
            .tracks
            .reorder
            .gesture
            .as_ref()
            .is_some_and(|g| g.moved);
        self.update_track_reorder(position);
        let captured = was_captured
            || self
                .tracks
                .reorder
                .gesture
                .as_ref()
                .is_some_and(|g| g.moved);
        let Some(g) = self.tracks.reorder.gesture.take() else {
            return captured;
        };
        if g.moved && self.drop_track_on_library(g.track, g.generation, g.revision, position, cx) {
            return true;
        }
        if g.moved
            && crate::editor::track_io::drop_track_header_on_input(
                self,
                g.track,
                g.generation,
                position,
                cx,
            )
        {
            return true;
        }
        if g.moved && crate::editor::device_panel::drop_track_key(self, g.track, position, cx) {
            return true;
        }
        // A wheel/scrollbar or final pointer event can arrive before a repaint.
        // Never commit a different gap than the user actually saw highlighted.
        if g.pending_page.is_some() || self.track_gap_witness(&g) != self.tracks.reorder.painted_gap
        {
            return captured;
        }
        if let Some(destination) = g.destination {
            self.tracks.reorder.pending = Some(Pending {
                mode: g.mode,
                console: g.console.clone(),
                generation: g.generation,
                revision: g.revision,
                tracks: g.tracks.clone(),
                destination,
                receipt: Receipt::new(g.generation),
            });
            let request = match destination {
                Destination::Gap(before) => Request::ReorderTracks {
                    project_generation: g.generation,
                    revision: g.revision,
                    tracks: g.tracks,
                    before,
                },
                Destination::Group { group, .. } => Request::ReparentTracks {
                    project_generation: g.generation,
                    revision: g.revision,
                    tracks: g.tracks,
                    destination: TrackDestination {
                        parent_group: Some(group),
                        before: None,
                    },
                },
            };
            if !self.enqueue(request) {
                self.retire_pending_track_reorder();
            }
        }
        captured
    }
    pub(in crate::editor) fn tick_track_reorder(&mut self, now: Instant) -> bool {
        let Some(g) = self.tracks.reorder.gesture.as_ref() else {
            return false;
        };
        if !self.track_reorder_current(g) {
            return self.cancel_track_reorder();
        }
        if g.mode == EditorMode::Session {
            return self.tick_console_reorder(now);
        }
        let Some(b) = self.timeline_caches.arrangement_bounds else {
            return false;
        };
        let (x, y) = g.pointer;
        if !g.moved
            || x < b.left
            || x > b.left + b.width
            || y < b.top
            || y > b.top + b.height
            || now.saturating_duration_since(g.last_scroll) < Duration::from_millis(50)
        {
            return false;
        }
        let direction = if y < b.top + 24.0 {
            -1.0
        } else if y > b.top + b.height - 24.0 {
            1.0
        } else {
            return false;
        };
        let pointer = gpui::point(px(x), px(y));
        let offset = self.tracks.scroll.offset();
        let next_y = (f32::from(offset.y) - direction * 24.0)
            .clamp(-f32::from(self.tracks.scroll.max_offset().height), 0.0);
        if let Some(g) = self.tracks.reorder.gesture.as_mut() {
            g.last_scroll = now;
        }
        if next_y == f32::from(offset.y) {
            return false;
        }
        self.tracks
            .scroll
            .set_offset(gpui::point(offset.x, px(next_y)));
        self.timeline_caches.drag_layout_generation =
            self.timeline_caches.drag_layout_generation.wrapping_add(1);
        if let Some(g) = self.tracks.reorder.gesture.as_mut() {
            g.last_scroll = now;
        }
        self.update_track_reorder(pointer);
        true
    }
    /// Turn one Console page after a held edge; no destination exists until
    /// the new page and its matching target have both painted.
    pub(super) fn tick_console_reorder(&mut self, now: Instant) -> bool {
        let Some(g) = self.tracks.reorder.gesture.as_ref() else {
            return false;
        };
        let Some(layout) = g.console.as_ref() else {
            return false;
        };
        if !g.moved
            || g.pending_page.is_some()
            || now.saturating_duration_since(g.last_scroll) < Duration::from_millis(450)
        {
            return false;
        }
        let left = f32::from(layout.bounds.origin.x);
        let top = f32::from(layout.bounds.origin.y);
        let end = left + (f32::from(layout.bounds.size.width) - layout.scene_width).max(0.0);
        let bottom = top + f32::from(layout.bounds.size.height);
        let (x, y) = g.pointer;
        if x < left || x > end || y < top || y > bottom {
            return false;
        }
        let size = self.session_grid.visible_columns.max(1);
        let current = layout.page.range.start;
        let widths = &self.session_grid.mixer_resize;
        let (next, offset) = if x <= left + 24.0 {
            (widths.previous_page(current), 0.)
        } else if x >= end - 24.0 {
            widths.next_page(current, size)
        } else {
            return false;
        };
        if next == current && offset == self.session_grid.scroll_sub_px {
            return false;
        }
        if let Some(g) = self.tracks.reorder.gesture.as_mut() {
            g.pending_page = Some(next);
            g.last_scroll = now;
            g.destination = None;
        }
        self.tracks.reorder.painted_gap = None;
        self.session_grid.track_start = next;
        self.session_grid.scroll_sub_px = offset;
        true
    }

    pub(in crate::editor) fn track_reorder_line(
        &self,
        theme: impl theme::ThemeSource,
    ) -> Option<Div> {
        if self.track_io_drag_hovering_input() {
            return None;
        }
        let destination = self
            .tracks
            .reorder
            .pending
            .as_ref()
            .filter(|p| p.mode == EditorMode::Arrangement)
            .map(|p| p.destination)
            .or_else(|| {
                self.tracks
                    .reorder
                    .gesture
                    .as_ref()
                    .filter(|g| g.mode == EditorMode::Arrangement)?
                    .destination
            })?;
        let bounds = self.timeline_caches.arrangement_bounds?;
        let state = self.state.as_ref()?;
        let tracks = self.arrangement_track_indices();
        let (target, after) = match destination {
            Destination::Gap(before) => (before, false),
            Destination::Group { group, last_child } => {
                (last_child.or(Some(group)), last_child.is_some())
            }
        };
        let index = match target {
            Some(id) => {
                let ordinal = tracks
                    .iter()
                    .position(|i| state.project.tracks().get(*i).is_some_and(|t| t.id() == id))?;
                self.arrangement_list_row(ordinal) + usize::from(after)
            }
            None => self.tracks.scroll.list.item_count(),
        };
        let top = self.tracks.scroll.list.logical_scroll_top();
        let mut y = -f32::from(top.offset_in_item);
        if index >= top.item_ix {
            for row in top.item_ix..index {
                y += self.arrangement_list_row_height(row)?;
            }
        } else {
            for row in index..top.item_ix {
                y -= self.arrangement_list_row_height(row)?;
            }
        }
        if y < 0.0 || y > bounds.height {
            return None;
        }
        let color = rgb(theme::color_in(theme, theme::PaletteRole::Secondary));
        if let Destination::Group { group, last_child } = destination {
            if last_child.is_some() {
                let inset = self.timeline_nav.track_hierarchy_indent.pixels(group)
                    + crate::editor::track_hierarchy_indent::RAIL_WIDTH;
                return Some(
                    div()
                        .debug_selector(|| "track-group-end-insertion-line".into())
                        .absolute()
                        .right_0()
                        .w(px((self.track_header_width() - inset).max(0.0)))
                        .top(px((y - 2.0).max(0.0)))
                        .h(px(2.0))
                        .bg(color),
                );
            }
            return Some(
                div()
                    .debug_selector(|| "track-group-drop-target".into())
                    .absolute()
                    .right_0()
                    .w(px(self.track_header_width()))
                    .top(px(y))
                    .h(px(self.track_height(group)))
                    .border_2()
                    .border_color(color),
            );
        }
        Some(
            div()
                .debug_selector(|| "track-insertion-line".into())
                .absolute()
                .left_0()
                .right_0()
                .top(px(y.max(1.0) - 1.0))
                .h(px(2.0))
                .bg(color),
        )
    }
    pub(in crate::editor) fn track_reorder_events(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui::Canvas<()> {
        let entity = cx.entity();
        canvas(
            |_, _, _| (),
            move |_, _, window, cx| {
                let view = entity.read(cx);
                if view.reorder_header_focused(window)
                    && let Some(g) = view.tracks.reorder.gesture.as_ref()
                    && view.mode == g.mode
                    && view.console_gesture_current(window)
                    && g.moved
                    && g.generation == view.project_generation
                    && view
                        .state
                        .as_ref()
                        .is_some_and(|s| s.revision == g.revision)
                {
                    window.renew_pointer_capture(entity.entity_id(), gpui::CursorStyle::ClosedHand);
                }
                let moved = entity.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if !phase.capture() {
                        return;
                    }
                    moved.update(cx, |v, cx| {
                        let pointer = (f32::from(event.position.x), f32::from(event.position.y));
                        let activates = event.pressed_button == Some(MouseButton::Left)
                            && pointer.0.is_finite()
                            && pointer.1.is_finite()
                            && v.tracks
                                .reorder
                                .gesture
                                .as_ref()
                                .is_some_and(|g| !g.moved && g.crosses_threshold(pointer));
                        if activates && !v.capture_track_reorder(window, cx) {
                            // Another owner retained the pointer; preserve its event.
                            if v.cancel_track_reorder() {
                                cx.notify();
                            }
                            return;
                        }
                        let changed = if !v.reorder_header_focused(window)
                            || !v.console_gesture_current(window)
                        {
                            v.cancel_track_reorder()
                        } else if event.pressed_button == Some(MouseButton::Left) {
                            v.update_track_reorder(event.position)
                        } else {
                            v.cancel_track_reorder()
                        };
                        if changed {
                            cx.notify();
                            cx.stop_propagation();
                        }
                    });
                });
                let up = entity.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if !phase.capture() || event.button != MouseButton::Left {
                        return;
                    }
                    up.update(cx, |v, cx| {
                        let candidate = v.tracks.reorder.gesture.is_some();
                        let captured = if v.console_gesture_current(window) {
                            v.finish_track_reorder(event.position, cx)
                        } else {
                            v.cancel_track_reorder()
                        };
                        if candidate {
                            // Publish availability when the Click candidate ends,
                            // including when release falls outside its header.
                            cx.notify();
                        }
                        if captured {
                            cx.stop_propagation();
                        }
                    });
                });
            },
        )
        .absolute()
        .inset_0()
    }
    pub(in crate::editor) fn pending_track_reorder_matches(&self, request: &Request) -> bool {
        let Some(p) = &self.tracks.reorder.pending else {
            return false;
        };
        if !p.receipt.is_queued() {
            return false;
        }
        match (request, p.destination) {
            (
                Request::ReorderTracks {
                    project_generation,
                    revision,
                    tracks,
                    before,
                },
                Destination::Gap(target),
            ) => {
                *project_generation == p.generation
                    && *revision == p.revision
                    && tracks == &p.tracks
                    && *before == target
            }
            (
                Request::ReparentTracks {
                    project_generation,
                    revision,
                    tracks,
                    destination,
                },
                Destination::Group { group, .. },
            ) => {
                *project_generation == p.generation
                    && *revision == p.revision
                    && tracks == &p.tracks
                    && *destination
                        == TrackDestination {
                            parent_group: Some(group),
                            before: None,
                        }
            }
            _ => false,
        }
    }
    pub(in crate::editor) fn track_reorder_submitted(&mut self) {
        if let Some(p) = self.tracks.reorder.pending.as_mut() {
            p.receipt.submitted(self.worker_requests_pending);
        }
    }
    pub(in crate::editor) fn retire_pending_track_reorder(&mut self) -> bool {
        self.tracks.reorder.pending.take().is_some()
    }
    pub(in crate::editor) fn track_reorder_complete(&mut self, event: &Event) {
        if self.tracks.reorder.pending.as_mut().is_some_and(|p| {
            p.receipt.observe(
                self.project_generation,
                event.project_replaced,
                event.request_complete,
            ) != Disposition::Waiting
        }) {
            self.retire_pending_track_reorder();
        }
        if event.project_replaced
            || self
                .tracks
                .reorder
                .gesture
                .as_ref()
                .is_some_and(|g| g.revision != event.state.revision)
        {
            self.cancel_track_reorder();
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn launcher_track_widths_reorder_uses_painted_gaps_and_pages(cx: &mut gpui::TestAppContext) {
    use crate::editor::track_reorder_ui_test::live_tracks;
    use gpui::{Modifiers, point};
    let (mut visual, editor, ids) = live_tracks(cx, 16, false);
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.set_mode(EditorMode::Session);
            view.focus.focus(window);
            cx.notify();
        });
    });
    visual.run_until_parked();
    let bounds = |v: &mut gpui::VisualTestContext, prefix: &str, index: usize| {
        v.debug_bounds(Box::leak(
            format!("{prefix}-{}", ids[index].value()).into_boxed_str(),
        ))
        .unwrap()
    };
    let from = bounds(&mut visual, "console-column-resize", 0).center();
    let to = point(from.x - px(180.), from.y);
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let from = bounds(&mut visual, "session-track", 2).center();
    let second = bounds(&mut visual, "session-track", 1);
    let gap = point(second.left() + px(10.), from.y);
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(gap, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual
            .debug_bounds("console-track-insertion-line")
            .unwrap()
            .left(),
        second.left()
    );
    let edge = point(
        visual.debug_bounds("session-scenes-header").unwrap().left() - px(2.),
        from.y,
    );
    visual.simulate_mouse_move(edge, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let page = editor.update(&mut visual, |view, cx| {
        let page = view.session_grid.visible_columns;
        assert!(view.tick_track_reorder(Instant::now() + Duration::from_secs(1)));
        cx.notify();
        page
    });
    visual.run_until_parked();
    assert_eq!(
        bounds(&mut visual, "session-track", page).left(),
        second.left() - px(24.)
    );
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(edge, MouseButton::Left, Modifiers::default());
}
