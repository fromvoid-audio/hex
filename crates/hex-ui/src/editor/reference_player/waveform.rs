//! Interactive zoomable waveform canvas with click-to-play, drag-to-loop,
//! draggable loop edges, 4 stored cue/loop markers, and live playhead.
use super::*;
use gpui::{
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Point, ScrollDelta, ScrollWheelEvent, canvas,
    fill, point, size,
};

const EDGE_HIT_PX: f32 = 8.0;
const DRAG_THRESHOLD_PX: f32 = 4.0;

impl ReferencePlayerState {
    /// An enabled, open-ended loop extends through the final playback frame.
    fn loop_region(&self) -> Option<(u64, u64)> {
        let end = if self.loop_enabled && self.loop_end == 0 {
            self.total_frames
        } else {
            self.loop_end
        };
        (end > self.loop_start).then_some((self.loop_start, end))
    }
}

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

    fn reference_pan(&mut self, origin: u64, delta_fraction: f64, cx: &mut Context<Self>) {
        let rp = &mut self.device_panel.reference_player;
        if rp.total_frames == 0 {
            return;
        }
        let span = rp.view_end.saturating_sub(rp.view_start);
        if span >= rp.total_frames {
            return;
        }
        let shift = (span as f64 * delta_fraction).round() as i64;
        let next_start = origin
            .saturating_add_signed(shift)
            .min(rp.total_frames - span);
        rp.view_start = next_start;
        rp.view_end = next_start + span;
        cx.notify();
    }

    fn drag_reference_pan(&mut self, x: Pixels, release: bool, cx: &mut Context<Self>) {
        let rp = &mut self.device_panel.reference_player;
        let Some((anchor, origin)) = rp.pan_anchor else {
            return;
        };
        if release {
            rp.pan_anchor = None;
        }
        if let Some(bounds) = rp.bounds.get()
            && bounds.size.width > px(1.0)
        {
            self.reference_pan(origin, f64::from((anchor - x) / bounds.size.width), cx);
        }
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
        if let Some((start, end)) = rp.loop_region() {
            let distance = |edge| {
                if (rp.view_start..=rp.view_end).contains(&edge) {
                    (px_x - self.reference_frame_to_x(edge, bounds)).abs()
                } else {
                    f32::INFINITY
                }
            };
            let left = distance(start);
            let right = distance(end);
            let drag = if left.min(right) <= EDGE_HIT_PX {
                // Pick the nearer edge even when a short loop's hit zones overlap.
                if left <= right {
                    Some(WaveformDragKind::ResizeLeft {
                        anchor: frame,
                        start,
                        end,
                    })
                } else {
                    Some(WaveformDragKind::ResizeRight {
                        anchor: frame,
                        start,
                        end,
                    })
                }
            } else if event.modifiers.shift && (start..=end).contains(&frame) {
                Some(WaveformDragKind::SlideLoop {
                    anchor: frame,
                    orig_start: start,
                    orig_end: end,
                })
            } else {
                None
            };
            if let Some(drag) = drag {
                self.device_panel.reference_player.drag = Some(drag);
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

    fn update_reference_drag(
        &mut self,
        position: Point<Pixels>,
        release: bool,
        cx: &mut Context<Self>,
    ) {
        let rp = &mut self.device_panel.reference_player;
        let Some(drag) = rp.drag else { return };
        let total = rp.total_frames;
        if release {
            rp.drag = None;
            cx.notify();
        }
        let Some(frame) = self.pointer_to_reference_frame(position) else {
            return;
        };
        let (start, end) = match drag {
            WaveformDragKind::Pending { anchor_x, .. }
                if (f32::from(position.x) - anchor_x).abs() < DRAG_THRESHOLD_PX =>
            {
                if release && self.reference_seek_to(frame, cx) {
                    self.set_reference_audition(true, cx);
                }
                return;
            }
            WaveformDragKind::Pending { anchor, .. } | WaveformDragKind::DrawLoop { anchor } => {
                if !release {
                    self.device_panel.reference_player.drag =
                        Some(WaveformDragKind::DrawLoop { anchor });
                }
                (anchor.min(frame), anchor.max(frame))
            }
            WaveformDragKind::ResizeLeft { anchor, start, end } => (
                start
                    .saturating_add_signed(frame as i64 - anchor as i64)
                    .min(end - 1),
                end,
            ),
            WaveformDragKind::ResizeRight { anchor, start, end } => (
                start,
                end.saturating_add_signed(frame as i64 - anchor as i64)
                    .clamp(start + 1, total),
            ),
            WaveformDragKind::SlideLoop {
                anchor,
                orig_start,
                orig_end,
            } => {
                let len = orig_end - orig_start;
                let start = orig_start
                    .saturating_add_signed(frame as i64 - anchor as i64)
                    .min(total - len);
                (start, start + len)
            }
        };
        if start < end {
            let drawing = matches!(
                drag,
                WaveformDragKind::Pending { .. } | WaveformDragKind::DrawLoop { .. }
            );
            let enabled = drawing || self.device_panel.reference_player.loop_enabled;
            self.apply_reference_loop(enabled, start, end, cx);
            if release && drawing {
                self.reference_seek_to(start, cx);
            }
        }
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
        let waveform = rp.waveform.clone();
        let loading = rp.loading_key.is_some();
        let error = rp.error.clone();
        let bounds_cell = rp.bounds.clone();
        let total = rp.total_frames;
        let view_start = rp.view_start;
        let view_end = rp.view_end.max(view_start + 1);
        let loop_enabled = rp.loop_enabled;
        let region = rp.loop_region();
        let region_color = if self.reference_loop_modified() {
            theme::element_colors(active_theme, ElementColor::Rose).accent
        } else if loop_enabled {
            amber
        } else {
            primary
        };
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

                if total == 0 || view_end <= view_start {
                    return;
                }
                let span = (view_end - view_start) as f64;
                let frame_x = |frame: u64| -> f32 {
                    f32::from(bounds.left())
                        + w * ((frame as f64 - view_start as f64) / span) as f32
                };

                // Only the fill clips to the view. Handles belong to actual loop edges.
                if let Some((loop_start, loop_end)) = region {
                    let x0 = frame_x(loop_start)
                        .clamp(f32::from(bounds.left()), f32::from(bounds.right()));
                    let x1 = frame_x(loop_end)
                        .clamp(f32::from(bounds.left()), f32::from(bounds.right()));
                    if x1 > x0 {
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
                    }
                }

                if let Some(waveform) = &waveform {
                    paint_reference_waveform(
                        window,
                        bounds,
                        waveform,
                        view_start as usize..view_end as usize,
                        amber,
                    );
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
            .children(
                region
                    .into_iter()
                    .flat_map(|(start, end)| [(start, true), (end, false)])
                    .filter(move |(frame, _)| {
                        view_start < view_end && (view_start..=view_end).contains(frame)
                    })
                    .map(move |(frame, left)| {
                        let fraction = (frame - view_start) as f32 / (view_end - view_start) as f32;
                        let color = rgb(region_color);
                        div()
                            .absolute()
                            .left(gpui::relative(fraction))
                            .ml(px(-EDGE_HIT_PX))
                            .w(px(2.0 * EDGE_HIT_PX))
                            .h_full()
                            .cursor(gpui::CursorStyle::ResizeLeftRight)
                            .debug_selector(move || {
                                if left {
                                    "reference-loop-start"
                                } else {
                                    "reference-loop-end"
                                }
                                .into()
                            })
                            .child(
                                div()
                                    .absolute()
                                    .left(px(EDGE_HIT_PX - 1.0))
                                    .w(px(2.0))
                                    .h_full()
                                    .bg(color),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .bottom_0()
                                    .w(px(EDGE_HIT_PX))
                                    .h(px(7.0))
                                    .bg(color)
                                    .when(left, |grip| grip.right_0())
                                    .when(!left, |grip| grip.left_0()),
                            )
                    }),
            )
            .children(status_overlay)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if view.device_panel.reference_player.pan_anchor.is_none() {
                        view.reference_waveform_mouse_down(event, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let rp = &mut view.device_panel.reference_player;
                    if rp.drag.is_none() {
                        rp.pan_anchor = Some((event.position.x, rp.view_start));
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|view, event: &MouseUpEvent, _, cx| {
                    view.drag_reference_pan(event.position.x, true, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Middle,
                cx.listener(|view, event: &MouseUpEvent, _, cx| {
                    view.drag_reference_pan(event.position.x, true, cx);
                }),
            )
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Middle) {
                    view.drag_reference_pan(event.position.x, false, cx);
                }
                if event.pressed_button == Some(MouseButton::Left)
                    && view.device_panel.reference_player.drag.is_some()
                {
                    view.update_reference_drag(event.position, false, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, event: &MouseUpEvent, _, cx| {
                    if view.device_panel.reference_player.drag.is_some() {
                        cx.stop_propagation();
                        view.update_reference_drag(event.position, true, cx);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, event: &MouseUpEvent, _, cx| {
                    view.update_reference_drag(event.position, true, cx);
                }),
            )
            .on_scroll_wheel(cx.listener(|view, event: &ScrollWheelEvent, _, cx| {
                cx.stop_propagation();
                if view.device_panel.reference_player.pan_anchor.is_some() {
                    return;
                }
                let (dx, dy) = match event.delta {
                    ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
                    ScrollDelta::Lines(l) => (l.x * 16.0, l.y * 16.0),
                };
                if event.modifiers.shift || dx.abs() > dy.abs() {
                    let delta = if dx.abs() > dy.abs() { -dx } else { -dy };
                    view.reference_pan(
                        view.device_panel.reference_player.view_start,
                        f64::from(delta) / 240.0,
                        cx,
                    );
                } else if dy.abs() > 0.5 {
                    let anchor = view.pointer_to_reference_frame(event.position);
                    view.reference_zoom(dy > 0.0, anchor, cx);
                }
            }))
    }
}

/// Resolve one signed range per display pixel. At sample zoom use the original
/// stereo traces, with no interpolation of precomputed overview peaks.
fn paint_reference_waveform(
    window: &mut gpui::Window,
    bounds: Bounds<Pixels>,
    waveform: &hex_session::CachedWaveform,
    visible: std::ops::Range<usize>,
    amber: u32,
) {
    let width = f32::from(bounds.size.width);
    let columns = ((width * window.scale_factor()).ceil() as usize).clamp(1, 4096);
    let half_height = f32::from(bounds.size.height) * 0.44;
    let y = |sample: f32| bounds.center().y - px(sample.clamp(-1.0, 1.0) * half_height);
    let ink = Hsla::from(rgb(amber)).opacity(0.8);
    if visible.len() > 1
        && let Some(frames) = waveform.bounded_samples(visible.clone(), columns)
    {
        let channels = if waveform.has_identical_channels() {
            1
        } else {
            2
        };
        for channel in 0..channels {
            let mut trace = gpui::PathBuilder::stroke(px(1.25));
            trace.move_to(point(bounds.left(), y(frames[0][channel])));
            for (index, frame) in frames.iter().enumerate().skip(1) {
                let x = bounds.left() + px(width * index as f32 / frames.len() as f32);
                trace.line_to(point(x, y(frame[channel])));
            }
            if let Ok(path) = trace.build() {
                window.paint_path(path, ink);
            }
        }
        return;
    }
    let columns = columns.min(visible.len());
    // Limit direct sample scans to deep zoom. Wider views use cached extrema.
    let step = width / columns as f32;
    let boundary = |i: usize| visible.start + i * visible.len() / columns;
    for column in 0..columns {
        let start = boundary(column);
        let end = boundary(column + 1);
        let peaks = if end - start <= 512 {
            waveform.bounded_exact_peaks_for_frames(start, end, 512)
        } else {
            waveform.peaks_for_frames(start, end)
        };
        let Some([l, r]) = peaks else {
            continue;
        };
        let top = y(l.max.max(r.max));
        let bottom = y(l.min.min(r.min));
        window.paint_quad(fill(
            Bounds::new(
                point(bounds.left() + px(column as f32 * step), top),
                size(px(step), (bottom - top).max(px(1.0))),
            ),
            ink,
        ));
    }
}
