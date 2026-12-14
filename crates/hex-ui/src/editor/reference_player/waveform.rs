//! Interactive zoomable waveform canvas with click-to-seek, drag-to-loop,
//! draggable loop edges, 4 stored cue/loop markers, and live playhead.
use super::*;
use gpui::{
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Point, ScrollDelta, ScrollWheelEvent, canvas,
    fill, point, size,
};

const EDGE_HIT_PX: f32 = 6.0;
const DRAG_THRESHOLD_PX: f32 = 4.0;

impl EditorView {
    pub(super) fn reference_zoom(
        &mut self,
        zoom_in: bool,
        anchor_frame: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let rp = &mut self.device_panel.reference_player;
        if rp.total_frames == 0 {
            return;
        }
        let span = rp.view_end.saturating_sub(rp.view_start).max(1);
        let target_span = if zoom_in {
            (span / 2).max(MIN_VIEW_FRAMES.min(rp.total_frames))
        } else {
            (span.saturating_mul(2)).min(rp.total_frames)
        };
        let center = anchor_frame.unwrap_or_else(|| rp.view_start + span / 2);
        let frac = (center.saturating_sub(rp.view_start)) as f64 / span as f64;
        let new_start = center
            .saturating_sub((target_span as f64 * frac).round() as u64)
            .min(rp.total_frames.saturating_sub(target_span));
        rp.view_start = new_start;
        rp.view_end = (new_start + target_span).min(rp.total_frames);
        cx.notify();
    }

    fn reference_pan(&mut self, delta_fraction: f64, cx: &mut Context<Self>) {
        let rp = &mut self.device_panel.reference_player;
        if rp.total_frames == 0 {
            return;
        }
        let span = rp.view_end.saturating_sub(rp.view_start);
        if span >= rp.total_frames {
            return;
        }
        let shift = (span as f64 * delta_fraction).round() as i64;
        let max_start = rp.total_frames.saturating_sub(span) as i64;
        let next_start = (rp.view_start as i64 + shift).clamp(0, max_start) as u64;
        rp.view_start = next_start;
        rp.view_end = next_start + span;
        cx.notify();
    }

    fn pointer_to_reference_frame(&self, position: Point<Pixels>) -> Option<u64> {
        let bounds = self.device_panel.reference_player.bounds.get()?;
        let width = f32::from(bounds.size.width);
        if width <= 1.0 {
            return None;
        }
        let rp = &self.device_panel.reference_player;
        let span = rp.view_end.saturating_sub(rp.view_start);
        if span == 0 {
            return None;
        }
        let local_x = (f32::from(position.x - bounds.left()) / width).clamp(0.0, 1.0);
        Some(rp.view_start + (span as f64 * f64::from(local_x)).round() as u64)
    }

    fn reference_frame_to_x(&self, frame: u64, bounds: Bounds<Pixels>) -> f32 {
        let rp = &self.device_panel.reference_player;
        let span = rp.view_end.saturating_sub(rp.view_start).max(1);
        let frac = (frame as f64 - rp.view_start as f64) / span as f64;
        f32::from(bounds.left()) + f32::from(bounds.size.width) * frac as f32
    }

    fn reference_waveform_mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(bounds) = self.device_panel.reference_player.bounds.get() else {
            return;
        };
        let Some(frame) = self.pointer_to_reference_frame(event.position) else {
            return;
        };
        let rp = &self.device_panel.reference_player;
        let px_x = f32::from(event.position.x);
        let has_loop = rp.loop_end > rp.loop_start;
        if has_loop {
            let left_x = self.reference_frame_to_x(rp.loop_start, bounds);
            let right_x = self.reference_frame_to_x(rp.loop_end, bounds);
            if (px_x - left_x).abs() <= EDGE_HIT_PX {
                self.device_panel.reference_player.drag =
                    Some(WaveformDragKind::ResizeLeft { end: rp.loop_end });
                cx.notify();
                return;
            }
            if (px_x - right_x).abs() <= EDGE_HIT_PX {
                self.device_panel.reference_player.drag = Some(WaveformDragKind::ResizeRight {
                    start: rp.loop_start,
                });
                cx.notify();
                return;
            }
            if event.modifiers.shift && frame >= rp.loop_start && frame <= rp.loop_end {
                self.device_panel.reference_player.drag = Some(WaveformDragKind::SlideLoop {
                    anchor: frame,
                    orig_start: rp.loop_start,
                    orig_end: rp.loop_end,
                });
                cx.notify();
                return;
            }
        }
        self.device_panel.reference_player.drag = Some(WaveformDragKind::Pending {
            anchor: frame,
            anchor_x: px_x,
        });
        cx.notify();
    }

    fn reference_waveform_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.device_panel.reference_player.drag else {
            return;
        };
        let Some(frame) = self.pointer_to_reference_frame(event.position) else {
            return;
        };
        let total = self.device_panel.reference_player.total_frames;
        match drag {
            WaveformDragKind::Pending { anchor, anchor_x } => {
                if (f32::from(event.position.x) - anchor_x).abs() >= DRAG_THRESHOLD_PX {
                    self.device_panel.reference_player.drag =
                        Some(WaveformDragKind::DrawLoop { anchor });
                    let lo = anchor.min(frame);
                    let hi = anchor.max(frame);
                    if hi > lo {
                        self.apply_reference_loop(true, lo, hi, cx);
                    }
                }
            }
            WaveformDragKind::DrawLoop { anchor } => {
                let lo = anchor.min(frame);
                let hi = anchor.max(frame);
                if hi > lo {
                    self.apply_reference_loop(true, lo, hi, cx);
                }
            }
            WaveformDragKind::ResizeLeft { end } => {
                let lo = frame.min(end.saturating_sub(1));
                if end > lo {
                    self.apply_reference_loop(true, lo, end, cx);
                }
            }
            WaveformDragKind::ResizeRight { start } => {
                let hi = frame.max(start.saturating_add(1)).min(total);
                if hi > start {
                    self.apply_reference_loop(true, start, hi, cx);
                }
            }
            WaveformDragKind::SlideLoop {
                anchor,
                orig_start,
                orig_end,
            } => {
                let len = orig_end.saturating_sub(orig_start);
                let delta = frame as i64 - anchor as i64;
                let max_start = total.saturating_sub(len) as i64;
                let next_start = (orig_start as i64 + delta).clamp(0, max_start) as u64;
                self.apply_reference_loop(true, next_start, next_start + len, cx);
            }
        }
    }

    fn reference_waveform_mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.device_panel.reference_player.drag.take() else {
            return;
        };
        if let WaveformDragKind::Pending { anchor, .. } = drag {
            let target = self
                .pointer_to_reference_frame(event.position)
                .unwrap_or(anchor);
            self.reference_seek_to(target, cx);
        } else if let WaveformDragKind::DrawLoop { anchor } = drag {
            let end_frame = self
                .pointer_to_reference_frame(event.position)
                .unwrap_or(anchor);
            let lo = anchor.min(end_frame);
            let hi = anchor.max(end_frame);
            if hi > lo {
                self.apply_reference_loop(true, lo, hi, cx);
                self.reference_seek_to(lo, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn reference_waveform_body(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let rp = &self.device_panel.reference_player;
        let bg = active_theme.color(theme::PaletteRole::Background);
        let text = active_theme.color(theme::PaletteRole::Text);
        let muted = active_theme.color(theme::PaletteRole::Muted);
        let border = active_theme.color(theme::PaletteRole::Border);
        let primary = active_theme.color(theme::PaletteRole::Primary);
        let amber = theme::element_colors(active_theme, ElementColor::Amber).accent;
        let peaks = rp.peaks.clone();
        let loading = rp.loading_key.is_some();
        let error = rp.error.clone();
        let bounds_cell = rp.bounds.clone();
        let total = rp.total_frames;
        let view_start = rp.view_start;
        let view_end = rp.view_end.max(view_start + 1);
        let loop_enabled = rp.loop_enabled;
        let loop_start = rp.loop_start;
        let loop_end = rp.loop_end;
        let playhead = rp.current_position();
        let slots: [Option<(u64, Option<u64>, bool)>; REFERENCE_SLOT_COUNT] = self
            .reference_track()
            .map(|track| {
                std::array::from_fn(|i| {
                    track.slots[i]
                        .as_ref()
                        .map(|s| (s.start_frame, s.end_frame, s.loop_enabled))
                })
            })
            .unwrap_or([None; REFERENCE_SLOT_COUNT]);
        let active_slot = self.reference_track().and_then(|track| track.active_slot);

        let wave_canvas = canvas(
            move |bounds, _, _| {
                bounds_cell.set(Some(bounds));
            },
            move |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                if w <= 1.0 || h <= 1.0 {
                    return;
                }
                let mid_y = f32::from(bounds.top()) + h * 0.5;
                // Center axis line.
                window.paint_quad(fill(
                    Bounds::new(
                        point(bounds.left(), px(mid_y)),
                        size(bounds.size.width, px(1.0)),
                    ),
                    Hsla::from(rgb(border)).opacity(0.6),
                ));

                if total == 0 {
                    return;
                }
                let span = (view_end - view_start) as f64;
                let frame_x = |frame: u64| -> f32 {
                    f32::from(bounds.left())
                        + w * ((frame as f64 - view_start as f64) / span) as f32
                };

                // Active loop region fill + edge handles.
                let eff_loop_end = if loop_end == 0 { total } else { loop_end };
                if (loop_enabled || loop_end > loop_start) && eff_loop_end > loop_start {
                    let x0 = frame_x(loop_start)
                        .clamp(f32::from(bounds.left()), f32::from(bounds.right()));
                    let x1 = frame_x(eff_loop_end)
                        .clamp(f32::from(bounds.left()), f32::from(bounds.right()));
                    if x1 > x0 {
                        let region_color = if loop_enabled { amber } else { primary };
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px(x0), bounds.top()),
                                size(px(x1 - x0), bounds.size.height),
                            ),
                            Hsla::from(rgb(region_color)).opacity(if loop_enabled {
                                0.16
                            } else {
                                0.08
                            }),
                        ));
                        // Draggable edge bars.
                        let edge_alpha = if loop_enabled { 0.9 } else { 0.45 };
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px(x0), bounds.top()),
                                size(px(2.0), bounds.size.height),
                            ),
                            Hsla::from(rgb(region_color)).opacity(edge_alpha),
                        ));
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px((x1 - 2.0).max(x0)), bounds.top()),
                                size(px(2.0), bounds.size.height),
                            ),
                            Hsla::from(rgb(region_color)).opacity(edge_alpha),
                        ));
                    }
                }

                // Waveform peak bars.
                if let Some(peaks) = peaks.as_ref()
                    && !peaks.is_empty()
                {
                    let cols = (w.floor() as usize).clamp(1, 2048);
                    let col_w = w / cols as f32;
                    let half_h = (h * 0.44).max(1.0);
                    let wave_fill = Hsla::from(rgb(amber)).opacity(0.72);
                    for col in 0..cols {
                        let f0 = view_start as f64 + span * (col as f64 / cols as f64);
                        let f1 = view_start as f64 + span * ((col + 1) as f64 / cols as f64);
                        let b0 = ((f0 / total as f64) * peaks.len() as f64).floor() as usize;
                        let b1 = ((f1 / total as f64) * peaks.len() as f64).ceil() as usize;
                        let start_idx = b0.min(peaks.len() - 1);
                        let end_idx = b1.max(start_idx + 1).min(peaks.len());
                        let mut peak = 0.0_f32;
                        for &p in &peaks[start_idx..end_idx] {
                            peak = peak.max(p);
                        }
                        let amp = (peak * half_h).max(1.0);
                        window.paint_quad(fill(
                            Bounds::new(
                                point(
                                    px(f32::from(bounds.left()) + col as f32 * col_w),
                                    px(mid_y - amp),
                                ),
                                size(px(col_w.max(1.0)), px(amp * 2.0)),
                            ),
                            wave_fill,
                        ));
                    }
                }

                // Stored cue/loop slot markers (1..4).
                for (index, slot) in slots.iter().enumerate() {
                    let Some((start, _, _)) = *slot else {
                        continue;
                    };
                    if start < view_start || start > view_end {
                        continue;
                    }
                    let sx = frame_x(start);
                    let is_active = active_slot == Some(index as u8);
                    let marker_color = if is_active { amber } else { primary };
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(sx), bounds.top()),
                            size(px(1.5), bounds.size.height),
                        ),
                        Hsla::from(rgb(marker_color)).opacity(if is_active { 0.95 } else { 0.65 }),
                    ));
                    // Small top flag tab for slot visibility.
                    window.paint_quad(fill(
                        Bounds::new(point(px(sx), bounds.top()), size(px(8.0), px(4.0))),
                        Hsla::from(rgb(marker_color)).opacity(if is_active { 0.95 } else { 0.7 }),
                    ));
                }

                // Live playhead line.
                if playhead >= view_start && playhead <= view_end {
                    let px_head = frame_x(playhead);
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(px_head - 0.75), bounds.top()),
                            size(px(1.5), bounds.size.height),
                        ),
                        rgb(text),
                    ));
                }
            },
        )
        .absolute()
        .inset_0();

        let status_overlay = if let Some(err) = error {
            Some(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(amber))
                    .child(theme::text(err)),
            )
        } else if loading {
            Some(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(muted))
                    .child(theme::text("decoding reference track…")),
            )
        } else {
            None
        };

        div()
            .id("reference-waveform")
            .debug_selector(|| "reference-waveform".into())
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .bg(rgb(bg))
            .cursor_pointer()
            .child(wave_canvas)
            .children(status_overlay)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    view.reference_waveform_mouse_down(event, cx);
                }),
            )
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left)
                    && view.device_panel.reference_player.drag.is_some()
                {
                    view.reference_waveform_mouse_move(event, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, event: &MouseUpEvent, _, cx| {
                    if view.device_panel.reference_player.drag.is_some() {
                        cx.stop_propagation();
                        view.reference_waveform_mouse_up(event, cx);
                    }
                }),
            )
            .on_scroll_wheel(cx.listener(|view, event: &ScrollWheelEvent, _, cx| {
                cx.stop_propagation();
                let (dx, dy) = match event.delta {
                    ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
                    ScrollDelta::Lines(l) => (l.x * 16.0, l.y * 16.0),
                };
                if event.modifiers.shift || dx.abs() > dy.abs() {
                    let delta = if dx.abs() > dy.abs() { -dx } else { -dy };
                    view.reference_pan(f64::from(delta) / 240.0, cx);
                } else if dy.abs() > 0.5 {
                    let anchor = view.pointer_to_reference_frame(event.position);
                    view.reference_zoom(dy > 0.0, anchor, cx);
                }
            }))
    }
}
