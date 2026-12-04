//! Bounded, read-only multiband scrolling waveform plot (MiniMeters-inspired).
//!
//! Displays a right-aligned rolling history of Main stereo peak/RMS slices
//! tinted per column by normalized Low/Mid/High band energy. The caller owns
//! DSP, band splitting, freshness, and resolved theme colors.

use crate::ControlStyle;
use gpui::{
    Bounds, ContentMask, Corners, Div, Edges, Hsla, Pixels, SharedString, TextRun, Window, canvas,
    div, fill, point, prelude::*, px, quad, rgb, size,
};
use std::sync::Arc;

/// Maximum accepted rolling waveform columns per frame.
pub const MAX_MULTIBAND_WAVEFORM_COLUMNS: usize = 1024;

const PLOT_INSET_X: f32 = 6.0;
const PLOT_INSET_TOP: f32 = 6.0;
const PLOT_INSET_BOTTOM: f32 = 6.0;
const MIN_COLUMN_WIDTH_PX: f32 = 1.5;

/// One pre-analyzed time slice of stereo amplitude and 3-band spectral energy.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MultibandWaveformSample {
    pub peak_l: f32,
    pub peak_r: f32,
    pub rms: f32,
    pub low: f32,
    pub mid: f32,
    pub high: f32,
}

/// Caller-supplied RGB colors (`0xRRGGBB`) for 3-band waveform coloring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MultibandWaveformPalette {
    pub low: u32,
    pub mid: u32,
    pub high: u32,
    pub neutral: u32,
    pub clipping: u32,
}

/// Immutable scrolling waveform snapshot shared across renders.
#[derive(Clone, Debug, PartialEq)]
pub struct MultibandWaveformData {
    /// Chronological slices (oldest -> newest), rendered right-aligned so new
    /// audio enters at the right edge and scrolls smoothly left.
    pub columns: Arc<[MultibandWaveformSample]>,
    /// Rolling window capacity in columns (`>= columns.len()`).
    pub capacity: usize,
    /// Optional subtle uppercase/lowercase corner label (caller-formatted).
    pub label: Option<SharedString>,
}

impl Default for MultibandWaveformData {
    fn default() -> Self {
        Self {
            columns: Arc::from([]),
            capacity: 512,
            label: None,
        }
    }
}

#[inline]
fn sanitize_non_negative(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[inline]
fn unpack_rgb(hex: u32) -> (f32, f32, f32) {
    (
        ((hex >> 16) & 0xff) as f32,
        ((hex >> 8) & 0xff) as f32,
        (hex & 0xff) as f32,
    )
}

#[inline]
fn pack_rgb(r: f32, g: f32, b: f32) -> u32 {
    let r = r.round().clamp(0.0, 255.0) as u32;
    let g = g.round().clamp(0.0, 255.0) as u32;
    let b = b.round().clamp(0.0, 255.0) as u32;
    (r << 16) | (g << 8) | b
}

/// Blend Low, Mid, and High band energies into one perceptual RGB color.
///
/// Applies mild spectral-tilt compensation so natural pink-spectrum audio does
/// not collapse entirely into the low band.
pub fn multiband_column_color(
    low: f32,
    mid: f32,
    high: f32,
    palette: MultibandWaveformPalette,
) -> u32 {
    let wl = sanitize_non_negative(low) * 0.85;
    let wm = sanitize_non_negative(mid) * 1.35;
    let wh = sanitize_non_negative(high) * 2.15;
    let sum = wl + wm + wh;
    if sum <= 1.0e-6 || !sum.is_finite() {
        return palette.neutral;
    }
    let rl = wl / sum;
    let rm = wm / sum;
    let rh = wh / sum;
    let (lr, lg, lb) = unpack_rgb(palette.low);
    let (mr, mg, mb) = unpack_rgb(palette.mid);
    let (hr, hg, hb) = unpack_rgb(palette.high);
    pack_rgb(
        rl * lr + rm * mr + rh * hr,
        rl * lg + rm * mg + rh * hg,
        rl * lb + rm * mb + rh * hb,
    )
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

/// Render a bounded, read-only multiband scrolling waveform panel.
pub fn multiband_waveform(
    data: MultibandWaveformData,
    palette: MultibandWaveformPalette,
    style: ControlStyle,
) -> Div {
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
                    if !w.is_finite() || !h.is_finite() || w <= 2.0 || h <= 2.0 {
                        return;
                    }
                    let scale = window.scale_factor();
                    let line_px = hairline_px(scale);
                    let plot = Bounds::new(
                        bounds.origin + point(px(PLOT_INSET_X), px(PLOT_INSET_TOP)),
                        size(
                            (bounds.size.width - px(PLOT_INSET_X * 2.0)).max(px(0.0)),
                            (bounds.size.height - px(PLOT_INSET_TOP + PLOT_INSET_BOTTOM))
                                .max(px(0.0)),
                        ),
                    );
                    let plot_w = f32::from(plot.size.width);
                    let plot_h = f32::from(plot.size.height);
                    if plot_w <= 1.0 || plot_h <= 1.0 {
                        return;
                    }

                    let rail_hsla: Hsla = rgb(style.rail).into();
                    let border_hsla: Hsla = rgb(style.border).into();
                    let surface_hsla: Hsla = rgb(style.background).into();
                    let muted_hsla: Hsla = rgb(style.muted).into();
                    let mid_y = f32::from(plot.top()) + plot_h * 0.5;
                    let half_h = plot_h * 0.5;

                    with_layer(bounds, window, |window| {
                        // Subtle amplitude guides: 0 dBFS bounds, -6 dB (±0.5), and 0 centerline.
                        let minor_grid = rail_hsla.opacity(0.42);
                        let center_grid = rail_hsla.opacity(0.95);
                        for frac in [0.0_f32, 0.25, 0.75, 1.0] {
                            let y = snap_px(f32::from(plot.top()) + plot_h * frac, scale);
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(plot.left(), px(y)),
                                    size(plot.size.width, line_px),
                                ),
                                minor_grid,
                            ));
                        }
                        let snapped_mid = snap_px(mid_y, scale);
                        window.paint_quad(fill(
                            Bounds::new(
                                point(plot.left(), px(snapped_mid)),
                                size(plot.size.width, line_px),
                            ),
                            center_grid,
                        ));

                        // Paint scrolling multiband columns right-aligned inside the plot.
                        let cols =
                            &data.columns[..data.columns.len().min(MAX_MULTIBAND_WAVEFORM_COLUMNS)];
                        let capacity = data
                            .capacity
                            .max(cols.len())
                            .clamp(1, MAX_MULTIBAND_WAVEFORM_COLUMNS);
                        if !cols.is_empty() {
                            let max_buckets = (plot_w / MIN_COLUMN_WIDTH_PX)
                                .ceil()
                                .clamp(1.0, capacity as f32)
                                as usize;
                            let bucket_count = max_buckets.min(capacity);
                            let cols_per_bucket = capacity as f32 / bucket_count as f32;
                            let bucket_w = plot_w / bucket_count as f32;
                            let seam_overlap = 0.5 / scale.max(1.0);
                            let offset = capacity.saturating_sub(cols.len());
                            let clip_hsla: Hsla = rgb(palette.clipping).into();

                            window.with_content_mask(
                                Some(ContentMask { bounds: plot }),
                                |window| {
                                    for b in 0..bucket_count {
                                        let slot_start =
                                            (b as f32 * cols_per_bucket).floor() as usize;
                                        let slot_end = (((b + 1) as f32 * cols_per_bucket).ceil()
                                            as usize)
                                            .max(slot_start + 1)
                                            .min(capacity);
                                        if slot_end <= offset {
                                            continue;
                                        }
                                        let data_start = slot_start.saturating_sub(offset);
                                        let data_end =
                                            slot_end.saturating_sub(offset).min(cols.len());
                                        if data_start >= data_end {
                                            continue;
                                        }
                                        let mut peak_l = 0.0_f32;
                                        let mut peak_r = 0.0_f32;
                                        let mut rms_sum = 0.0_f32;
                                        let mut low_sum = 0.0_f32;
                                        let mut mid_sum = 0.0_f32;
                                        let mut high_sum = 0.0_f32;
                                        let count = (data_end - data_start) as f32;
                                        for sample in &cols[data_start..data_end] {
                                            peak_l =
                                                peak_l.max(sanitize_non_negative(sample.peak_l));
                                            peak_r =
                                                peak_r.max(sanitize_non_negative(sample.peak_r));
                                            rms_sum += sanitize_non_negative(sample.rms);
                                            low_sum += sanitize_non_negative(sample.low);
                                            mid_sum += sanitize_non_negative(sample.mid);
                                            high_sum += sanitize_non_negative(sample.high);
                                        }
                                        if peak_l < 1.0e-4 && peak_r < 1.0e-4 {
                                            continue;
                                        }
                                        let rms = rms_sum / count;
                                        let col_rgb = multiband_column_color(
                                            low_sum / count,
                                            mid_sum / count,
                                            high_sum / count,
                                            palette,
                                        );
                                        let col_hsla: Hsla = rgb(col_rgb).into();
                                        let x = f32::from(plot.left()) + b as f32 * bucket_w;
                                        let w_px = bucket_w + seam_overlap;

                                        // Outer peak envelope (L upward, R downward).
                                        let top_extent = (peak_l.min(1.0) * half_h).max(0.75);
                                        let bot_extent = (peak_r.min(1.0) * half_h).max(0.75);
                                        let top_y = mid_y - top_extent;
                                        let total_h = top_extent + bot_extent;
                                        window.paint_quad(fill(
                                            Bounds::new(
                                                point(px(x), px(top_y)),
                                                size(px(w_px), px(total_h)),
                                            ),
                                            col_hsla.opacity(0.56),
                                        ));

                                        // Inner RMS body for rich transient vs body contrast.
                                        let rms_top =
                                            (rms.min(peak_l).min(1.0) * half_h).min(top_extent);
                                        let rms_bot =
                                            (rms.min(peak_r).min(1.0) * half_h).min(bot_extent);
                                        if rms_top + rms_bot > 0.75 {
                                            window.paint_quad(fill(
                                                Bounds::new(
                                                    point(px(x), px(mid_y - rms_top)),
                                                    size(px(w_px), px(rms_top + rms_bot)),
                                                ),
                                                col_hsla.opacity(0.95),
                                            ));
                                        }

                                        // Clipping caps when exceeding 0 dBFS.
                                        if peak_l > 1.0 {
                                            window.paint_quad(fill(
                                                Bounds::new(
                                                    point(px(x), plot.top()),
                                                    size(px(w_px), px(2.0)),
                                                ),
                                                clip_hsla,
                                            ));
                                        }
                                        if peak_r > 1.0 {
                                            window.paint_quad(fill(
                                                Bounds::new(
                                                    point(px(x), plot.bottom() - px(2.0)),
                                                    size(px(w_px), px(2.0)),
                                                ),
                                                clip_hsla,
                                            ));
                                        }
                                    }
                                },
                            );
                        }

                        // Optional subtle upper-left label chip matching spectrum legend chips.
                        if let Some(label) = data.label.as_ref().filter(|l| !l.is_empty()) {
                            let font = window.text_style().font();
                            let run = TextRun {
                                len: label.len(),
                                font,
                                color: muted_hsla,
                                background_color: None,
                                underline: None,
                                strikethrough: None,
                            };
                            let shaped = window.text_system().shape_line(
                                label.clone(),
                                px(8.5),
                                &[run],
                                None,
                            );
                            let pill_w = f32::from(shaped.width) + 10.0;
                            let pill_h = 14.0;
                            let chip_x = f32::from(plot.left()) + 4.0;
                            let chip_y = f32::from(plot.top()) + 3.0;
                            if pill_w < plot_w * 0.6 && pill_h < plot_h * 0.5 {
                                window.paint_quad(quad(
                                    Bounds::new(
                                        point(px(chip_x), px(chip_y)),
                                        size(px(pill_w), px(pill_h)),
                                    ),
                                    Corners::all(px(3.0)),
                                    surface_hsla.opacity(0.76),
                                    Edges::all(line_px),
                                    border_hsla.opacity(0.45),
                                    gpui::BorderStyle::Solid,
                                ));
                                let _ = shaped.paint(
                                    point(px(chip_x + 5.0), px(chip_y + 2.0)),
                                    px(10.0),
                                    window,
                                    cx,
                                );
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

    const PALETTE: MultibandWaveformPalette = MultibandWaveformPalette {
        low: 0xe85a5a,
        mid: 0x4ed19b,
        high: 0x5ca8ff,
        neutral: 0x888888,
        clipping: 0xe34b4b,
    };

    #[test]
    fn multiband_color_maps_pure_bands_and_handles_invalid_inputs() {
        assert_eq!(multiband_column_color(1.0, 0.0, 0.0, PALETTE), PALETTE.low);
        assert_eq!(multiband_column_color(0.0, 1.0, 0.0, PALETTE), PALETTE.mid);
        assert_eq!(multiband_column_color(0.0, 0.0, 1.0, PALETTE), PALETTE.high);
        assert_eq!(
            multiband_column_color(0.0, 0.0, 0.0, PALETTE),
            PALETTE.neutral
        );
        assert_eq!(
            multiband_column_color(f32::NAN, f32::INFINITY, -1.0, PALETTE),
            PALETTE.neutral
        );
        let blended = multiband_column_color(0.5, 0.5, 0.0, PALETTE);
        assert_ne!(blended, PALETTE.low);
        assert_ne!(blended, PALETTE.mid);
    }
}
