//! Interactive zoomable waveform canvas with click-to-play, drag-to-loop,
//! draggable loop edges, 4 stored cue/loop markers, and live playhead.
use super::*;
use crate::editor::waveform_player::{self, Action, EDGE_HIT_PX, Input, Mode, Range, Timeline};
use gpui::{canvas, fill, point, size};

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
        let view = Range {
            start: rp.view_start,
            end: rp.view_end,
        };
        let next = view.zoom_at(
            anchor_frame.unwrap_or_else(|| view.start + view.frames() / 2),
            rp.total_frames,
            zoom_in,
            256,
        );
        (rp.view_start, rp.view_end) = (next.start, next.end);
        cx.notify();
    }

    fn reference_input(&mut self, input: Input<'_>, cx: &mut Context<Self>) {
        let rp = &mut self.device_panel.reference_player;
        let Some(bounds) = rp.bounds.get() else {
            return;
        };
        let timeline = Timeline {
            bounds,
            frames: rp.total_frames,
            view: Range {
                start: rp.view_start,
                end: rp.view_end,
            },
            region: rp.loop_region().map(|(start, end)| Range { start, end }),
            mode: Mode::Reference,
        };
        match rp.gestures.update(timeline, input, |frame, _| frame) {
            Some(Action::View(range)) => {
                (rp.view_start, rp.view_end) = (range.start, range.end);
                cx.notify();
            }
            Some(Action::Seek(frame)) => {
                if self.reference_seek_to(frame, cx) {
                    self.set_reference_audition(true, cx);
                }
            }
            Some(Action::Region {
                range,
                drawing,
                release,
            }) => {
                let enabled = drawing || rp.loop_enabled;
                self.apply_reference_loop(enabled, range.start, range.end, cx);
                if drawing && release {
                    self.reference_seek_to(range.start, cx);
                }
            }
            None => {}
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
        let waveform_color = if rp.monitor_reference && rp.is_playing() {
            amber
        } else {
            muted
        };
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
                        waveform_color,
                    );
                }

                if let Some((start, end)) = region {
                    let left = frame_x(start).max(f32::from(bounds.left()));
                    let right = frame_x(end).min(f32::from(bounds.right()));
                    if right - left >= 2. * EDGE_HIT_PX + 10. {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px((left + right) * 0.5 - 5.), bounds.bottom() - px(4.)),
                                size(px(10.), px(3.)),
                            ),
                            rgb(region_color),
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

        let body = div()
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
            .children(status_overlay);
        waveform_player::bind(body, cx, Self::reference_input)
    }
}

fn paint_reference_waveform(
    window: &mut gpui::Window,
    bounds: Bounds<Pixels>,
    waveform: &hex_session::CachedWaveform,
    visible: std::ops::Range<usize>,
    color: u32,
) {
    let width = f32::from(bounds.size.width);
    let columns = ((width * window.scale_factor()).ceil() as usize).clamp(1, 4096);
    let half_height = f32::from(bounds.size.height) * 0.44;
    let y = |sample: f32| bounds.center().y - px(sample.clamp(-1.0, 1.0) * half_height);
    let ink = Hsla::from(rgb(color)).opacity(0.8);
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
