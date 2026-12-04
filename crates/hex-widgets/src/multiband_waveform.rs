//! Bounded, read-only multiband scrolling waveform plot (MiniMeters-inspired).
//!
//! Displays a right-aligned rolling history of Main stereo peak/RMS slices
//! tinted per column by normalized Low/Mid/High band energy. The caller owns
//! DSP, band splitting, freshness, and resolved theme colors.

use crate::ControlStyle;
use gpui::{
    Bounds, ContentMask, Corners, Div, Edges, Font, Hsla, Pixels, ShapedLine, SharedString,
    TextRun, Window, canvas, div, fill, point, prelude::*, px, quad, rgb, size,
};
use std::{cell::RefCell, rc::Rc, sync::Arc};

/// Maximum accepted rolling waveform columns per frame.
pub const MAX_MULTIBAND_WAVEFORM_COLUMNS: usize = 1024;

const MAX_LABEL_CACHE_ENTRIES: usize = 8;
const PLOT_INSET_X: f32 = 6.0;
const PLOT_INSET_TOP: f32 = 6.0;
const PLOT_INSET_BOTTOM: f32 = 6.0;
const MIN_STRIDE_BAR_WIDTH_PX: f32 = 0.75;

#[derive(Clone, Debug, PartialEq, Eq)]
struct LabelCacheKey {
    label: SharedString,
    muted_rgb: u32,
    font: Font,
}

struct LabelCache {
    capacity: usize,
    entries: Vec<(LabelCacheKey, Rc<ShapedLine>)>,
}

impl LabelCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: Vec::with_capacity(capacity.max(1)),
        }
    }

    fn get_or_insert_with(
        &mut self,
        key: LabelCacheKey,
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
    static WAVEFORM_LABEL_CACHE: RefCell<LabelCache> =
        RefCell::new(LabelCache::new(MAX_LABEL_CACHE_ENTRIES));
}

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
    /// Monotonic total count of committed columns (`0` for static snapshots).
    /// Anchors column grouping in world-space so peaks never shimmer across
    /// bucket boundaries as audio scrolls.
    pub column_cursor: u64,
    /// Fractional progress (`-2.0..=1.0`) relative to `column_cursor` for
    /// continuous sub-pixel horizontal scrolling (values `<= 1.0` guarantee
    /// the rightmost committed column never leaves an empty right-edge gap).
    pub sub_column_phase: f32,
    /// Optional subtle uppercase/lowercase corner label (caller-formatted).
    pub label: Option<SharedString>,
}

impl Default for MultibandWaveformData {
    fn default() -> Self {
        Self {
            columns: Arc::from([]),
            capacity: 512,
            column_cursor: 0,
            sub_column_phase: 0.0,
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

#[derive(Clone, Copy)]
struct UnpackedPalette {
    low: (f32, f32, f32),
    mid: (f32, f32, f32),
    high: (f32, f32, f32),
    neutral: u32,
}

impl UnpackedPalette {
    #[inline]
    fn from_palette(palette: MultibandWaveformPalette) -> Self {
        Self {
            low: unpack_rgb(palette.low),
            mid: unpack_rgb(palette.mid),
            high: unpack_rgb(palette.high),
            neutral: palette.neutral,
        }
    }

    #[inline]
    fn blend(&self, low: f32, mid: f32, high: f32) -> u32 {
        let wl = sanitize_non_negative(low) * 0.85;
        let wm = sanitize_non_negative(mid) * 1.35;
        let wh = sanitize_non_negative(high) * 2.15;
        let sum = wl + wm + wh;
        if sum <= 1.0e-6 || !sum.is_finite() {
            return self.neutral;
        }
        let inv = 1.0 / sum;
        let rl = wl * inv;
        let rm = wm * inv;
        let rh = wh * inv;
        pack_rgb(
            rl * self.low.0 + rm * self.mid.0 + rh * self.high.0,
            rl * self.low.1 + rm * self.mid.1 + rh * self.high.1,
            rl * self.low.2 + rm * self.mid.2 + rh * self.high.2,
        )
    }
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
    UnpackedPalette::from_palette(palette).blend(low, mid, high)
}

#[inline]
fn world_stride(col_w: f32) -> usize {
    let mut stride = 1usize;
    while stride < 8 && col_w * (stride as f32) < MIN_STRIDE_BAR_WIDTH_PX {
        stride <<= 1;
    }
    stride
}

/// Compute world-space anchored left X coordinate and width for a contiguous
/// slice of columns starting at monotonic ID `first_id`.
#[inline]
fn column_group_geometry(
    plot_right: f32,
    col_w: f32,
    head_col: u64,
    phase: f32,
    live_scrolling: bool,
    first_id: u64,
    group_len: usize,
) -> (f32, f32) {
    let lookahead = if live_scrolling { 1.0_f64 } else { 0.0_f64 };
    let head_pos = head_col as f64 + f64::from(phase) - lookahead;
    let x = plot_right - ((head_pos - first_id as f64) as f32) * col_w;
    let w = (group_len as f32) * col_w;
    (x, w)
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

                        // Paint scrolling multiband columns right-aligned inside the plot,
                        // anchored in monotonic world-space with sub-column phase so peaks
                        // glide continuously without shimmering across bucket boundaries.
                        let cols =
                            &data.columns[..data.columns.len().min(MAX_MULTIBAND_WAVEFORM_COLUMNS)];
                        let capacity = data
                            .capacity
                            .max(cols.len())
                            .clamp(1, MAX_MULTIBAND_WAVEFORM_COLUMNS);
                        if !cols.is_empty() {
                            let col_w = plot_w / capacity as f32;
                            let stride = world_stride(col_w);
                            let live_scrolling = data.column_cursor > 1;
                            let head_col = if data.column_cursor >= cols.len() as u64 {
                                data.column_cursor
                            } else {
                                cols.len() as u64
                            };
                            let cursor_base = head_col - cols.len() as u64;
                            let phase = if data.sub_column_phase.is_finite() {
                                data.sub_column_phase.clamp(-2.0, 1.0)
                            } else {
                                0.0
                            };
                            let plot_left = f32::from(plot.left());
                            let plot_right = f32::from(plot.right());
                            let seam_overlap = 0.5 / scale.max(1.0);
                            let clip_hsla: Hsla = rgb(palette.clipping).into();
                            let unpacked = UnpackedPalette::from_palette(palette);
                            let stride_u64 = stride as u64;

                            window.with_content_mask(
                                Some(ContentMask { bounds: plot }),
                                |window| {
                                    let mut idx = 0usize;
                                    while idx < cols.len() {
                                        let first_id = cursor_base + idx as u64;
                                        let next_boundary =
                                            ((first_id / stride_u64) + 1) * stride_u64;
                                        let group_len = ((next_boundary - first_id) as usize)
                                            .min(cols.len() - idx);
                                        let data_end = idx + group_len;

                                        let (x, raw_w) = column_group_geometry(
                                            plot_right,
                                            col_w,
                                            head_col,
                                            phase,
                                            live_scrolling,
                                            first_id,
                                            group_len,
                                        );
                                        let w_px = raw_w + seam_overlap;
                                        if x + w_px < plot_left || x > plot_right {
                                            idx = data_end;
                                            continue;
                                        }

                                        let mut peak_l = 0.0_f32;
                                        let mut peak_r = 0.0_f32;
                                        let mut rms_sum = 0.0_f32;
                                        let mut low_sum = 0.0_f32;
                                        let mut mid_sum = 0.0_f32;
                                        let mut high_sum = 0.0_f32;
                                        for sample in &cols[idx..data_end] {
                                            peak_l =
                                                peak_l.max(sanitize_non_negative(sample.peak_l));
                                            peak_r =
                                                peak_r.max(sanitize_non_negative(sample.peak_r));
                                            rms_sum += sanitize_non_negative(sample.rms);
                                            low_sum += sanitize_non_negative(sample.low);
                                            mid_sum += sanitize_non_negative(sample.mid);
                                            high_sum += sanitize_non_negative(sample.high);
                                        }
                                        idx = data_end;
                                        if peak_l < 1.0e-4 && peak_r < 1.0e-4 {
                                            continue;
                                        }
                                        let inv_count = 1.0 / group_len as f32;
                                        let rms = rms_sum * inv_count;
                                        let col_rgb = unpacked.blend(
                                            low_sum * inv_count,
                                            mid_sum * inv_count,
                                            high_sum * inv_count,
                                        );
                                        let col_hsla: Hsla = rgb(col_rgb).into();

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

                        // Optional subtle upper-left label chip matching spectrum legend chips,
                        // reusing the cached shaped run across animated frames.
                        if let Some(label) = data.label.as_ref().filter(|l| !l.is_empty()) {
                            let font = window.text_style().font();
                            let key = LabelCacheKey {
                                label: label.clone(),
                                muted_rgb: style.muted,
                                font: font.clone(),
                            };
                            let shaped = WAVEFORM_LABEL_CACHE.with(|cache| {
                                cache.borrow_mut().get_or_insert_with(key, || {
                                    let run = TextRun {
                                        len: label.len(),
                                        font,
                                        color: muted_hsla,
                                        background_color: None,
                                        underline: None,
                                        strikethrough: None,
                                    };
                                    window.text_system().shape_line(
                                        label.clone(),
                                        px(8.5),
                                        &[run],
                                        None,
                                    )
                                })
                            });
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

    #[test]
    fn world_space_scrolling_stays_continuous_across_column_commits_without_jumps() {
        let plot_right = 400.0;
        let col_w = 0.75;
        let tracked_id = 100_u64;
        // Just before column 512 commits (head_col=512, phase=0.999)
        let (x_before, w_before) =
            column_group_geometry(plot_right, col_w, 512, 0.999, true, tracked_id, 2);
        // Immediately after column 512 commits (head_col=513, phase=0.0)
        let (x_after, w_after) =
            column_group_geometry(plot_right, col_w, 513, 0.0, true, tracked_id, 2);
        assert_eq!(w_before, w_after);
        assert!(
            ((x_before - x_after) - 0.001 * col_w).abs() < 1e-4,
            "continuous sub-pixel motion across column commit: before={x_before}, after={x_after}"
        );
        // Stride scales cleanly in powers of 2 so grouped columns keep world-space identity.
        assert_eq!(world_stride(1.0), 1);
        assert_eq!(world_stride(0.5), 2);
        assert_eq!(world_stride(0.25), 4);
        assert_eq!(world_stride(0.1), 8);
    }
}
