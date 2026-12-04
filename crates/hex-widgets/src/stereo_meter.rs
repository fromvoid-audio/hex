//! Bounded, read-only compact stereo meter: MiniMeters-style polar goniometer
//! (stereometer), phase correlation bar (`-1` .. `+1`), and slim L/R level bars.
//!
//! Pure presentation; the caller owns DSP, smoothing, freshness, and colors.

use crate::{ControlStyle, MeterColors, MeterLevel};
use gpui::{
    Bounds, ContentMask, Corners, Div, Edges, Hsla, Path, Pixels, Point, SharedString, TextRun,
    Window, canvas, div, fill, point, prelude::*, px, quad, rgb, size,
};
use std::sync::Arc;

/// Maximum accepted stereo Lissajous pairs per repaint.
pub const MAX_STEREO_SCOPE_POINTS: usize = 512;

const INSET: f32 = 6.0;
const CORRELATION_ROW_HEIGHT: f32 = 13.0;
const METER_RAIL_WIDTH: f32 = 14.0;
const METER_BAR_WIDTH: f32 = 4.0;
const METER_BAR_GAP: f32 = 2.0;
const SOLID_CONTENT_UV: Point<f32> = Point { x: 0.0, y: 1.0 };

/// Immutable Main stereo field and level snapshot supplied by the caller.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StereoMeterData {
    /// Recent linear `[L, R]` stereo pairs (`-1.0..=1.0` nominal).
    pub scope_points: Arc<[[f32; 2]]>,
    /// Phase correlation in `-1.0..=1.0` (`+1` in-phase mono, `-1` out-of-phase).
    pub correlation: f32,
    /// Stereo balance in `-1.0..=1.0` (`-1` hard left, `+1` hard right).
    pub balance: f32,
    /// Linear peak magnitude for left channel (`>= 0`).
    pub peak_l: f32,
    /// Linear peak magnitude for right channel (`>= 0`).
    pub peak_r: f32,
    /// Linear RMS magnitude for left channel (`>= 0`).
    pub rms_l: f32,
    /// Linear RMS magnitude for right channel (`>= 0`).
    pub rms_r: f32,
}

/// Project a stereo `(l, r)` pair into normalized 45-degree rotated goniometer
/// coordinates `[side_x, mid_y]` in `-1.0..=1.0`.
///
/// - Mono (`L == R`) lies on the vertical Mid axis (`x == 0`).
/// - Anti-phase (`L == -R`) lies on the horizontal Side axis (`y == 0`).
/// - Left-only tilts 45 degrees upper-left (`-x, +y`); Right-only tilts upper-right (`+x, +y`).
pub fn goniometer_point(l: f32, r: f32) -> [f32; 2] {
    let l = if l.is_finite() { l } else { 0.0 };
    let r = if r.is_finite() { r } else { 0.0 };
    let x = ((r - l) * 0.5).clamp(-1.0, 1.0);
    let y = ((l + r) * 0.5).clamp(-1.0, 1.0);
    [x, y]
}

#[inline]
fn sanitize_unit(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn snap_px(val: f32, scale: f32) -> f32 {
    if scale > 0.0 && val.is_finite() {
        (val * scale).round() / scale
    } else {
        val
    }
}

#[inline]
fn hairline_px(scale: f32) -> Pixels {
    px(1.0 / scale.max(1.0))
}

fn can_reserve_layer(bounds: Bounds<Pixels>, mask: Bounds<Pixels>, scale: f32) -> bool {
    let clipped = bounds.intersect(&mask);
    let reserved = clipped.scale(scale);
    !clipped.is_empty()
        && !reserved.is_empty()
        && [
            reserved.left(),
            reserved.right(),
            reserved.top(),
            reserved.bottom(),
        ]
        .into_iter()
        .all(|edge| f64::from(edge).is_finite())
}

fn with_layer(bounds: Bounds<Pixels>, window: &mut Window, paint: impl FnOnce(&mut Window)) {
    let mask = window.content_mask().bounds;
    let scale = window.scale_factor();
    if can_reserve_layer(bounds, mask, scale) {
        window.paint_layer(bounds, paint);
    } else {
        paint(window);
    }
}

#[inline]
fn normalize_or(x: f32, y: f32, fallback: (f32, f32)) -> (f32, f32) {
    let len = (x * x + y * y).sqrt();
    if len > 1.0e-6 && len.is_finite() {
        (x / len, y / len)
    } else {
        fallback
    }
}

fn build_polyline_stroke(pts: &[(f32, f32)], width: Pixels) -> Option<Path<Pixels>> {
    let half = f32::from(width) * 0.5;
    if pts.len() < 2 || !half.is_finite() || half <= 0.0 {
        return None;
    }
    let uvs = (SOLID_CONTENT_UV, SOLID_CONTENT_UV, SOLID_CONTENT_UV);
    let mut path: Option<Path<Pixels>> = None;
    for pair in pts.windows(2) {
        let (x0, y0) = pair[0];
        let (x1, y1) = pair[1];
        let dx = x1 - x0;
        let dy = y1 - y0;
        if dx * dx + dy * dy < 1.0e-4 {
            continue;
        }
        let (nx, ny) = normalize_or(-dy, dx, (0.0, -1.0));
        let ox = nx * half;
        let oy = ny * half;
        let u0 = point(px(x0 + ox), px(y0 + oy));
        let l0 = point(px(x0 - ox), px(y0 - oy));
        let u1 = point(px(x1 + ox), px(y1 + oy));
        let l1 = point(px(x1 - ox), px(y1 - oy));
        let target = path.get_or_insert_with(|| Path::new(u0));
        target.push_triangle((u0, u1, l0), uvs);
        target.push_triangle((u1, l1, l0), uvs);
    }
    path
}

fn build_ring_stroke(cx: f32, cy: f32, radius: f32, width: Pixels) -> Option<Path<Pixels>> {
    if !radius.is_finite() || radius <= 1.0 {
        return None;
    }
    const SEGMENTS: usize = 48;
    let mut pts = Vec::with_capacity(SEGMENTS + 1);
    for i in 0..=SEGMENTS {
        let theta = std::f32::consts::TAU * i as f32 / SEGMENTS as f32;
        pts.push((cx + radius * theta.cos(), cy + radius * theta.sin()));
    }
    build_polyline_stroke(&pts, width)
}

/// Render a bounded, read-only compact stereo meter (goniometer + correlation + L/R bars).
pub fn stereo_meter(data: StereoMeterData, colors: MeterColors, style: ControlStyle) -> Div {
    div()
        .relative()
        .size_full()
        .overflow_hidden()
        .bg(rgb(style.background))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    let w = f32::from(bounds.size.width);
                    let h = f32::from(bounds.size.height);
                    if !w.is_finite() || !h.is_finite() || w <= 8.0 || h <= 8.0 {
                        return;
                    }
                    let scale = window.scale_factor();
                    let line_px = hairline_px(scale);
                    let rail_hsla: Hsla = rgb(style.rail).into();
                    let muted_hsla: Hsla = rgb(style.muted).into();
                    let accent_hsla: Hsla = rgb(style.accent).into();
                    let signal_hsla: Hsla = rgb(colors.signal).into();
                    let clip_hsla: Hsla = rgb(colors.clipping).into();

                    let show_meter_bars = w >= 64.0;
                    let meter_reserve = if show_meter_bars {
                        METER_RAIL_WIDTH + 4.0
                    } else {
                        0.0
                    };
                    let show_correlation = h >= 44.0;
                    let corr_reserve = if show_correlation {
                        CORRELATION_ROW_HEIGHT + 2.0
                    } else {
                        0.0
                    };

                    let scope_bounds = Bounds::new(
                        bounds.origin + point(px(INSET), px(INSET)),
                        size(
                            (bounds.size.width - px(INSET * 2.0 + meter_reserve)).max(px(0.0)),
                            (bounds.size.height - px(INSET * 2.0 + corr_reserve)).max(px(0.0)),
                        ),
                    );
                    let scope_w = f32::from(scope_bounds.size.width);
                    let scope_h = f32::from(scope_bounds.size.height);

                    with_layer(bounds, window, |window| {
                        // 1. Polar Goniometer / Stereometer
                        if scope_w > 12.0 && scope_h > 12.0 {
                            let radius = (scope_w.min(scope_h) * 0.5 - 2.0).max(4.0);
                            let center_x = f32::from(scope_bounds.left()) + scope_w * 0.5;
                            let center_y = f32::from(scope_bounds.top()) + scope_h * 0.5;
                            let guide_soft = rail_hsla.opacity(0.45);
                            let guide_ring = rail_hsla.opacity(0.75);

                            // Outer circle graticule
                            if let Some(ring) =
                                build_ring_stroke(center_x, center_y, radius, line_px)
                            {
                                window.paint_path(ring, guide_ring);
                            }
                            // Vertical (Mid) and Horizontal (Side) axes
                            let sx = snap_px(center_x, scale);
                            let sy = snap_px(center_y, scale);
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(px(sx), px(center_y - radius)),
                                    size(line_px, px(radius * 2.0)),
                                ),
                                guide_soft,
                            ));
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(px(center_x - radius), px(sy)),
                                    size(px(radius * 2.0), line_px),
                                ),
                                guide_soft,
                            ));
                            // L / R 45-degree diagonal axes
                            let diag = radius * std::f32::consts::FRAC_1_SQRT_2;
                            if let Some(l_axis) = build_polyline_stroke(
                                &[
                                    (center_x - diag, center_y - diag),
                                    (center_x + diag, center_y + diag),
                                ],
                                line_px,
                            ) {
                                window.paint_path(l_axis, guide_soft);
                            }
                            if let Some(r_axis) = build_polyline_stroke(
                                &[
                                    (center_x + diag, center_y - diag),
                                    (center_x - diag, center_y + diag),
                                ],
                                line_px,
                            ) {
                                window.paint_path(r_axis, guide_soft);
                            }

                            // Subtle `l` / `r` corner labels when scope has room
                            if radius >= 24.0 {
                                let font = window.text_style().font();
                                let label_color = muted_hsla.opacity(0.72);
                                for (text, align_right) in [("l", false), ("r", true)] {
                                    let s: SharedString = text.into();
                                    let run = TextRun {
                                        len: s.len(),
                                        font: font.clone(),
                                        color: label_color,
                                        background_color: None,
                                        underline: None,
                                        strikethrough: None,
                                    };
                                    let shaped =
                                        window.text_system().shape_line(s, px(8.0), &[run], None);
                                    let lx = if align_right {
                                        center_x + radius - f32::from(shaped.width)
                                    } else {
                                        center_x - radius
                                    };
                                    let ly = center_y - radius - 1.0;
                                    let _ =
                                        shaped.paint(point(px(lx), px(ly)), px(9.0), window, cx);
                                }
                            }

                            // Live Lissajous vectorscope trace
                            let points = &data.scope_points
                                [..data.scope_points.len().min(MAX_STEREO_SCOPE_POINTS)];
                            let mut screen_pts = Vec::with_capacity(points.len());
                            let mut has_signal = false;
                            for &[l, r] in points {
                                let [gx, gy] = goniometer_point(l, r);
                                if gx.abs() > 1.0e-4 || gy.abs() > 1.0e-4 {
                                    has_signal = true;
                                }
                                screen_pts.push((center_x + gx * radius, center_y - gy * radius));
                            }
                            window.with_content_mask(
                                Some(ContentMask {
                                    bounds: scope_bounds,
                                }),
                                |window| {
                                    if has_signal && screen_pts.len() >= 2 {
                                        if let Some(glow) =
                                            build_polyline_stroke(&screen_pts, px(2.4))
                                        {
                                            window.paint_path(glow, accent_hsla.opacity(0.20));
                                        }
                                        if let Some(trace) =
                                            build_polyline_stroke(&screen_pts, px(1.15))
                                        {
                                            window.paint_path(trace, accent_hsla.opacity(0.88));
                                        }
                                    } else {
                                        // Quiet resting center phosphor pip
                                        window.paint_quad(quad(
                                            Bounds::new(
                                                point(px(center_x - 1.5), px(center_y - 1.5)),
                                                size(px(3.0), px(3.0)),
                                            ),
                                            Corners::all(px(1.5)),
                                            muted_hsla.opacity(0.45),
                                            Edges::default(),
                                            gpui::transparent_black(),
                                            gpui::BorderStyle::Solid,
                                        ));
                                    }
                                },
                            );
                        }

                        // 2. Phase Correlation Meter (`-1` .. `0` .. `+1`)
                        if show_correlation && scope_w > 24.0 {
                            let corr = sanitize_unit(data.correlation);
                            let row_top =
                                f32::from(bounds.bottom()) - INSET - CORRELATION_ROW_HEIGHT;
                            let track_h = 3.0_f32;
                            let track_y =
                                snap_px(row_top + (CORRELATION_ROW_HEIGHT - track_h) * 0.5, scale);
                            let label_pad = if scope_w >= 64.0 { 10.0 } else { 0.0 };
                            let track_left = f32::from(scope_bounds.left()) + label_pad;
                            let track_w = (scope_w - label_pad * 2.0).max(8.0);
                            let mid_x = track_left + track_w * 0.5;

                            // Track well
                            window.paint_quad(quad(
                                Bounds::new(
                                    point(px(track_left), px(track_y)),
                                    size(px(track_w), px(track_h)),
                                ),
                                Corners::all(px(1.5)),
                                rail_hsla.opacity(0.65),
                                Edges::default(),
                                gpui::transparent_black(),
                                gpui::BorderStyle::Solid,
                            ));
                            // Center zero tick
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(px(snap_px(mid_x, scale)), px(track_y - 1.5)),
                                    size(line_px, px(track_h + 3.0)),
                                ),
                                muted_hsla.opacity(0.75),
                            ));
                            // Active correlation fill from center `0` toward `corr`
                            if corr.abs() > 0.005 {
                                let fill_color = if corr >= 0.0 { signal_hsla } else { clip_hsla };
                                let span = corr.abs() * (track_w * 0.5);
                                let fill_x = if corr >= 0.0 { mid_x } else { mid_x - span };
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(px(fill_x), px(track_y)),
                                        size(px(span), px(track_h)),
                                    ),
                                    fill_color.opacity(0.85),
                                ));
                                let tip_x = (mid_x + corr * (track_w * 0.5) - 1.0)
                                    .clamp(track_left, track_left + track_w - 2.0);
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(px(tip_x), px(track_y - 1.0)),
                                        size(px(2.0), px(track_h + 2.0)),
                                    ),
                                    fill_color,
                                ));
                            }

                            if label_pad > 0.0 {
                                let font = window.text_style().font();
                                let label_color = muted_hsla.opacity(0.72);
                                for (text, x_pos) in [
                                    ("-", f32::from(scope_bounds.left()) + 1.0),
                                    ("+", track_left + track_w + 3.0),
                                ] {
                                    let s: SharedString = text.into();
                                    let run = TextRun {
                                        len: s.len(),
                                        font: font.clone(),
                                        color: label_color,
                                        background_color: None,
                                        underline: None,
                                        strikethrough: None,
                                    };
                                    let shaped =
                                        window.text_system().shape_line(s, px(8.0), &[run], None);
                                    let _ = shaped.paint(
                                        point(px(x_pos), px(row_top + 1.5)),
                                        px(9.0),
                                        window,
                                        cx,
                                    );
                                }
                            }
                        }

                        // 3. Compact Stereo L/R Level Bars (Peak + RMS + Clip cap)
                        if show_meter_bars {
                            let rail_left = f32::from(bounds.right())
                                - INSET
                                - (METER_BAR_WIDTH * 2.0 + METER_BAR_GAP);
                            let rail_top = f32::from(bounds.top()) + INSET;
                            let rail_h = (h - INSET * 2.0).max(8.0);
                            let channels = [(data.peak_l, data.rms_l), (data.peak_r, data.rms_r)];
                            for (idx, (peak, rms)) in channels.into_iter().enumerate() {
                                let x = rail_left + idx as f32 * (METER_BAR_WIDTH + METER_BAR_GAP);
                                // Well
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(px(x), px(rail_top)),
                                        size(px(METER_BAR_WIDTH), px(rail_h)),
                                    ),
                                    rail_hsla.opacity(0.55),
                                ));
                                let peak_frac = MeterLevel::fraction_from_amplitude(peak);
                                let rms_frac =
                                    MeterLevel::fraction_from_amplitude(rms).min(peak_frac);
                                let level = MeterLevel::from_amplitude(peak, false);
                                let bar_hsla: Hsla = rgb(colors.color(level)).into();
                                if peak_frac > 0.0 {
                                    let ph = (peak_frac * rail_h).max(1.0);
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(px(x), px(rail_top + rail_h - ph)),
                                            size(px(METER_BAR_WIDTH), px(ph)),
                                        ),
                                        bar_hsla.opacity(0.55),
                                    ));
                                }
                                if rms_frac > 0.0 {
                                    let rh = (rms_frac * rail_h).max(1.0);
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(px(x), px(rail_top + rail_h - rh)),
                                            size(px(METER_BAR_WIDTH), px(rh)),
                                        ),
                                        bar_hsla.opacity(0.95),
                                    ));
                                }
                                if level == MeterLevel::Clipping {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(px(x), px(rail_top)),
                                            size(px(METER_BAR_WIDTH), px(2.0)),
                                        ),
                                        clip_hsla,
                                    ));
                                }
                            }
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goniometer_projection_maps_mono_antiphase_and_left_right_axes() {
        // Mono sits strictly on vertical Mid axis.
        let [mx, my] = goniometer_point(0.8, 0.8);
        assert!(mx.abs() < 1e-6);
        assert!((my - 0.8).abs() < 1e-6);

        // Anti-phase sits strictly on horizontal Side axis.
        let [ax, ay] = goniometer_point(0.8, -0.8);
        assert!((ax + 0.8).abs() < 1e-6);
        assert!(ay.abs() < 1e-6);

        // Left-only sits on upper-left 45-degree diagonal.
        let [lx, ly] = goniometer_point(1.0, 0.0);
        assert!((lx + 0.5).abs() < 1e-6);
        assert!((ly - 0.5).abs() < 1e-6);

        // Right-only sits on upper-right 45-degree diagonal.
        let [rx, ry] = goniometer_point(0.0, 1.0);
        assert!((rx - 0.5).abs() < 1e-6);
        assert!((ry - 0.5).abs() < 1e-6);

        // Non-finite inputs clamp cleanly to origin.
        assert_eq!(goniometer_point(f32::NAN, f32::INFINITY), [0.0, 0.0]);
    }
}
