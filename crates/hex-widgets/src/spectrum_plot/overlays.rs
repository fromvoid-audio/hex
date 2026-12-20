//! Spectrum plot badges, layer legend chips, crosshair guides, and floating HUD readout.
use super::SpectrumPlotConfig;
use super::axes::{hairline_px, snap_px, with_layer};
use crate::ControlStyle;
use gpui::{
    App, Bounds, ContentMask, Corners, Edges, Font, Hsla, Pixels, ShapedLine, SharedString,
    TextRun, Window, fill, point, px, quad, rgb, size,
};
use std::{cell::RefCell, rc::Rc};

const MAX_CHIP_LABEL_CACHE_ENTRIES: usize = 32;
const MAX_CROSSHAIR_LABEL_CACHE_ENTRIES: usize = 8;
const MAX_LEGEND_ITEMS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChipLabelKey {
    text: SharedString,
    color_rgb: u32,
    font_size_bits: u32,
    font: Font,
}

struct ChipLabelCache {
    capacity: usize,
    entries: Vec<(ChipLabelKey, Rc<ShapedLine>)>,
}

impl ChipLabelCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: Vec::with_capacity(capacity.max(1)),
        }
    }

    fn get_or_insert_with(
        &mut self,
        key: ChipLabelKey,
        build: impl FnOnce() -> ShapedLine,
    ) -> Rc<ShapedLine> {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            let entry = self.entries.remove(pos);
            let value = Rc::clone(&entry.1);
            self.entries.push(entry);
            return value;
        }
        let value = Rc::new(build());
        if self.entries.len() >= self.capacity {
            self.entries.remove(0);
        }
        self.entries.push((key, Rc::clone(&value)));
        value
    }
}

thread_local! {
    static CHIP_LABEL_CACHE: RefCell<ChipLabelCache> =
        RefCell::new(ChipLabelCache::new(MAX_CHIP_LABEL_CACHE_ENTRIES));
    static CROSSHAIR_LABEL_CACHE: RefCell<ChipLabelCache> =
        RefCell::new(ChipLabelCache::new(MAX_CROSSHAIR_LABEL_CACHE_ENTRIES));
}

/// Shade rejected frequencies after the traces but below the readout. The
/// curve shares the grid's dB spacing, with unity at the zero line.
pub(super) fn paint_response(
    plot: Bounds<Pixels>,
    response: &super::SpectrumPlotResponse,
    config: &SpectrumPlotConfig,
    style: ControlStyle,
    window: &mut Window,
) {
    let Some([low, high]) = response.outer_edges() else {
        return;
    };
    let span = config.max_dbfs - config.min_dbfs;
    if !span.is_finite() || span <= 0.0 {
        return;
    }
    let x = |fraction: f32| plot.left() + plot.size.width * fraction;
    let accent = Hsla::from(rgb(style.accent));
    let shade = Hsla::from(rgb(0x000000)).opacity(0.52);
    window.with_content_mask(Some(ContentMask { bounds: plot }), |window| {
        let mut paint = |start, end, color: Hsla| {
            if end > start {
                window.paint_quad(fill(
                    Bounds::new(
                        point(x(start), plot.top()),
                        size(x(end) - x(start), plot.size.height),
                    ),
                    color,
                ));
            }
        };
        let mut previous = 0.;
        for &[start, end] in response.passbands.iter() {
            if !(previous..=1.).contains(&start) || !(start..=1.).contains(&end) {
                return;
            }
            paint(previous, start, shade);
            paint(start, end, accent.opacity(0.075));
            previous = end;
        }
        paint(previous, 1., shade);
        for edge in [low, high] {
            let grip = px(12.0).min(plot.size.height);
            window.paint_quad(fill(
                Bounds::new(
                    point(x(edge) - px(2.0), plot.center().y - grip * 0.5),
                    size(px(4.0), grip),
                ),
                accent,
            ));
            if edge > 0.0 && edge < 1.0 {
                window.paint_quad(fill(
                    Bounds::new(
                        point(x(edge) - px(0.5), plot.top()),
                        size(px(1.0), plot.size.height),
                    ),
                    accent.opacity(0.56),
                ));
            }
        }
        let mut path = gpui::PathBuilder::stroke(px(1.6));
        for (index, &[position, db]) in response.curve_db.iter().take(super::MAX_POINTS).enumerate()
        {
            if !position.is_finite() || !db.is_finite() {
                return;
            }
            let offset = ((config.max_dbfs - db) / span).clamp(-1.0, 2.0);
            let p = point(
                x(position.clamp(0.0, 1.0)),
                plot.top() + px(1.0) + (plot.size.height - px(2.0)).max(px(0.0)) * offset,
            );
            if index == 0 {
                path.move_to(p);
            } else {
                path.line_to(p);
            }
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, accent);
        }
    });
}

pub(super) fn paint_overlays(
    bounds: Bounds<Pixels>,
    plot: Bounds<Pixels>,
    config: &SpectrumPlotConfig,
    style: ControlStyle,
    window: &mut Window,
    cx: &mut App,
) {
    let has_crosshair = config.crosshair.is_some();
    let has_badge = config.badge.is_some();
    let has_legend = !config.legend.is_empty();
    if !has_crosshair && !has_badge && !has_legend {
        return;
    }
    let scale = window.scale_factor();
    let line_px = hairline_px(scale);
    let font = window.text_style().font();
    let surface_hsla: Hsla = rgb(style.background).into();
    let border_hsla: Hsla = rgb(style.border).into();
    let text_hsla: Hsla = rgb(style.text).into();
    let muted_hsla: Hsla = rgb(style.muted).into();

    with_layer(bounds, window, |window| {
        // Upper-left subtle badge (e.g. "frozen") and compact track legend chips.
        let mut chip_x = f32::from(plot.left()) + 4.0;
        let chip_y = f32::from(plot.top()) + 3.0;
        let max_chip_right = f32::from(plot.left()) + f32::from(plot.size.width) * 0.52;
        if let Some(badge) = config.badge.as_ref()
            && !badge.is_empty()
        {
            let key = ChipLabelKey {
                text: badge.clone(),
                color_rgb: style.text,
                font_size_bits: 8.5_f32.to_bits(),
                font: font.clone(),
            };
            let shaped = CHIP_LABEL_CACHE.with(|cache| {
                cache.borrow_mut().get_or_insert_with(key, || {
                    let run = TextRun {
                        len: badge.len(),
                        font: font.clone(),
                        color: text_hsla,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    window
                        .text_system()
                        .shape_line(badge.clone(), px(8.5), &[run], None)
                })
            });
            let pill_w = f32::from(shaped.width) + 10.0;
            let pill_h = 14.0;
            if chip_x + pill_w <= max_chip_right {
                window.paint_quad(quad(
                    Bounds::new(point(px(chip_x), px(chip_y)), size(px(pill_w), px(pill_h))),
                    Corners::all(px(3.0)),
                    surface_hsla.opacity(0.86),
                    Edges::all(line_px),
                    border_hsla.opacity(0.9),
                    gpui::BorderStyle::Solid,
                ));
                let _ = shaped.paint(
                    point(px(chip_x + 5.0), px(chip_y + 2.0)),
                    px(10.0),
                    window,
                    cx,
                );
                chip_x += pill_w + 4.0;
            }
        }
        for item in config.legend.iter().take(MAX_LEGEND_ITEMS) {
            if item.label.is_empty() || item.color > 0xffffff {
                continue;
            }
            let key = ChipLabelKey {
                text: item.label.clone(),
                color_rgb: style.muted,
                font_size_bits: 8.5_f32.to_bits(),
                font: font.clone(),
            };
            let shaped = CHIP_LABEL_CACHE.with(|cache| {
                cache.borrow_mut().get_or_insert_with(key, || {
                    let run = TextRun {
                        len: item.label.len(),
                        font: font.clone(),
                        color: muted_hsla,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    window
                        .text_system()
                        .shape_line(item.label.clone(), px(8.5), &[run], None)
                })
            });
            let pill_w = f32::from(shaped.width) + 16.0;
            let pill_h = 14.0;
            if chip_x + pill_w > max_chip_right {
                break;
            }
            window.paint_quad(quad(
                Bounds::new(point(px(chip_x), px(chip_y)), size(px(pill_w), px(pill_h))),
                Corners::all(px(3.0)),
                surface_hsla.opacity(0.76),
                Edges::all(line_px),
                border_hsla.opacity(0.45),
                gpui::BorderStyle::Solid,
            ));
            let swatch = Bounds::new(
                point(px(chip_x + 4.0), px(chip_y + 4.5)),
                size(px(5.0), px(5.0)),
            );
            window.paint_quad(quad(
                swatch,
                Corners::all(px(2.5)),
                rgb(item.color),
                Edges::default(),
                gpui::transparent_black(),
                gpui::BorderStyle::Solid,
            ));
            let _ = shaped.paint(
                point(px(chip_x + 12.0), px(chip_y + 2.0)),
                px(10.0),
                window,
                cx,
            );
            chip_x += pill_w + 4.0;
        }

        // Interactive Prism-style crosshair + live curve dot + floating HUD pill.
        let Some(cross) = config.crosshair.as_ref() else {
            return;
        };
        if !cross.x.is_finite()
            || !cross.y.is_finite()
            || !(0.0..=1.0).contains(&cross.x)
            || !(0.0..=1.0).contains(&cross.y)
        {
            return;
        }
        let plot_w = f32::from(plot.size.width);
        let plot_h = f32::from(plot.size.height);
        let cx_px = snap_px(f32::from(plot.left()) + plot_w * cross.x, scale);
        let cy_px = snap_px(f32::from(plot.top()) + plot_h * (1.0 - cross.y), scale);
        let guide = muted_hsla.opacity(0.42);
        window.with_content_mask(Some(ContentMask { bounds: plot }), |window| {
            // Vertical guide
            window.paint_quad(fill(
                Bounds::new(
                    point(px(cx_px), plot.top()),
                    size(line_px, plot.size.height),
                ),
                guide,
            ));
            // Horizontal guide
            window.paint_quad(fill(
                Bounds::new(
                    point(plot.left(), px(cy_px)),
                    size(plot.size.width, line_px),
                ),
                guide,
            ));
            // Optional peak ring marker when peak sits noticeably above live trace
            if let Some(peak_y) = cross
                .peak_y
                .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
            {
                let py = f32::from(plot.top()) + plot_h * (1.0 - peak_y);
                let accent: Hsla = rgb(cross.color.min(0xffffff)).into();
                let ring =
                    Bounds::new(point(px(cx_px - 3.0), px(py - 3.0)), size(px(6.0), px(6.0)));
                window.paint_quad(quad(
                    ring,
                    Corners::all(px(3.0)),
                    surface_hsla.opacity(0.6),
                    Edges::all(px(1.0)),
                    accent.opacity(0.7),
                    gpui::BorderStyle::Solid,
                ));
            }
            // Luminous curve-snapped marker dot
            if let Some(trace_y) = cross
                .trace_y
                .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
            {
                let ty = f32::from(plot.top()) + plot_h * (1.0 - trace_y);
                let dot = Bounds::new(point(px(cx_px - 3.0), px(ty - 3.0)), size(px(6.0), px(6.0)));
                window.paint_quad(quad(
                    dot,
                    Corners::all(px(3.0)),
                    rgb(cross.color.min(0xffffff)),
                    Edges::all(px(1.0)),
                    surface_hsla.opacity(0.9),
                    gpui::BorderStyle::Solid,
                ));
            }
        });

        // Floating HUD pill showing frequency, musical note + cents, and dBFS.
        if cross.primary_label.is_empty() {
            return;
        }
        let primary_key = ChipLabelKey {
            text: cross.primary_label.clone(),
            color_rgb: style.text,
            font_size_bits: 9.0_f32.to_bits(),
            font: font.clone(),
        };
        let primary_shaped = CROSSHAIR_LABEL_CACHE.with(|cache| {
            cache.borrow_mut().get_or_insert_with(primary_key, || {
                let primary_run = TextRun {
                    len: cross.primary_label.len(),
                    font: font.clone(),
                    color: text_hsla,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                window.text_system().shape_line(
                    cross.primary_label.clone(),
                    px(9.0),
                    &[primary_run],
                    None,
                )
            })
        });
        let secondary_shaped = cross
            .secondary_label
            .as_ref()
            .filter(|s| !s.is_empty())
            .map(|text| {
                let key = ChipLabelKey {
                    text: text.clone(),
                    color_rgb: style.muted,
                    font_size_bits: 8.5_f32.to_bits(),
                    font: font.clone(),
                };
                CROSSHAIR_LABEL_CACHE.with(|cache| {
                    cache.borrow_mut().get_or_insert_with(key, || {
                        let run = TextRun {
                            len: text.len(),
                            font: font.clone(),
                            color: muted_hsla,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        window
                            .text_system()
                            .shape_line(text.clone(), px(8.5), &[run], None)
                    })
                })
            });
        let text_w = f32::from(primary_shaped.width).max(
            secondary_shaped
                .as_ref()
                .map_or(0.0, |s| f32::from(s.width)),
        );
        let pad_x = 6.0;
        let pad_y = 4.0;
        let box_w = text_w + pad_x * 2.0;
        let box_h = if secondary_shaped.is_some() {
            27.0
        } else {
            16.0
        };
        let margin = 10.0;
        let mut bx = if cx_px + margin + box_w <= f32::from(plot.right()) - 4.0 {
            cx_px + margin
        } else {
            cx_px - margin - box_w
        };
        let mut by = cy_px - box_h - 8.0;
        // Keep away from top floating controls strip (top 24px) when possible.
        let min_y = if f32::from(plot.size.height) > box_h + 26.0 {
            f32::from(plot.top()) + 22.0
        } else {
            f32::from(plot.top()) + 2.0
        };
        if by < min_y {
            by = cy_px + 10.0;
        }
        let max_y = (f32::from(plot.bottom()) - box_h - 2.0).max(f32::from(plot.top()) + 2.0);
        by = by.clamp(f32::from(plot.top()) + 2.0, max_y);
        let max_x = (f32::from(plot.right()) - box_w - 2.0).max(f32::from(plot.left()) + 2.0);
        bx = bx.clamp(f32::from(plot.left()) + 2.0, max_x);

        window.paint_quad(quad(
            Bounds::new(point(px(bx), px(by)), size(px(box_w), px(box_h))),
            Corners::all(px(3.0)),
            surface_hsla.opacity(0.92),
            Edges::all(line_px),
            border_hsla.opacity(0.85),
            gpui::BorderStyle::Solid,
        ));
        let _ = primary_shaped.paint(point(px(bx + pad_x), px(by + pad_y)), px(10.0), window, cx);
        if let Some(secondary) = secondary_shaped {
            let _ = secondary.paint(
                point(px(bx + pad_x), px(by + pad_y + 11.0)),
                px(10.0),
                window,
                cx,
            );
        }
    });
}
