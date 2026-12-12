//! Progressive loading-clip waveform geometry and painting.
//! Projects only verified completed prefix bins (`0..preview.bins.len()`) across
//! the clip's visible viewport slice without ever fabricating unloaded peaks.
use crate::{
    editor::{
        clip_name::CLIP_NAME_HEIGHT,
        tracks::clip_waveform_body,
        waveform::{WaveformAmplitudeScale, WaveformVerticalZoom, peak_vertical_bounds_with_zoom},
    },
    theme::{self, PaletteRole as Color},
};
use gpui::{Bounds, Div, Pixels, Point, div, point, prelude::*, px, relative, rgb, rgba};
use hex_session::{CachedPeak, import_batch_decode::LoadingWaveformPreview};
use hex_widgets::{
    MAX_WAVEFORM_COLUMNS, WaveformChannel, WaveformColors, WaveformEmphasis, WaveformEnvelope,
    WaveformEnvelopeMode, WaveformGeometry, WaveformStroke, waveform_plot_with_offset,
};
use std::sync::Arc;

/// Max binned columns (2 envelope points per column stays within `MAX_WAVEFORM_COLUMNS`).
const MAX_LOADING_COLUMNS: usize = MAX_WAVEFORM_COLUMNS / 2;

/// Projected visible loading-waveform geometry plus test coverage metrics.
pub(super) struct LoadingWaveformGeometry {
    pub(super) geometry: WaveformGeometry,
    #[cfg(test)]
    pub(super) loaded_columns: usize,
    #[cfg(test)]
    pub(super) total_columns: usize,
    #[cfg(test)]
    pub(super) visible_loaded_fraction: f32,
}

impl AsRef<WaveformGeometry> for LoadingWaveformGeometry {
    fn as_ref(&self) -> &WaveformGeometry {
        &self.geometry
    }
}

/// Normalized loaded progress within the visible clip slice `[vis_frac_start..vis_frac_end]`.
/// Returns `0.0` when nothing loaded reaches the visible slice and `1.0` when the
/// entire visible slice is covered by completed bins.
pub(super) fn visible_loaded_fraction(
    preview: &LoadingWaveformPreview,
    vis_frac_start: f64,
    vis_frac_end: f64,
) -> f32 {
    if preview.total_bins == 0
        || preview.bins.is_empty()
        || !vis_frac_start.is_finite()
        || !vis_frac_end.is_finite()
        || vis_frac_end <= vis_frac_start
    {
        return 0.0;
    }
    let loaded = (preview.bins.len().min(preview.total_bins) as f64 / preview.total_bins as f64)
        .clamp(0.0, 1.0);
    let span = (vis_frac_end - vis_frac_start).max(1e-12);
    ((loaded - vis_frac_start) / span).clamp(0.0, 1.0) as f32
}

/// Build `WaveformGeometry` for only the real completed prefix bins that fall
/// inside the visible normalized slice `[vis_frac_start..vis_frac_end]` of the clip.
/// Returns `None` when no completed bin overlaps the visible slice.
pub(super) fn build_loading_waveform_geometry(
    preview: &LoadingWaveformPreview,
    vis_frac_start: f64,
    vis_frac_end: f64,
    bounds: Bounds<Pixels>,
    scale: f32,
    amplitude_scale: WaveformAmplitudeScale,
    vertical_zoom: WaveformVerticalZoom,
) -> Option<LoadingWaveformGeometry> {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if preview.total_bins == 0
        || preview.bins.is_empty()
        || !width.is_finite()
        || width <= 0.0
        || !height.is_finite()
        || height <= 0.0
        || !scale.is_finite()
        || scale <= 0.0
        || !vis_frac_start.is_finite()
        || !vis_frac_end.is_finite()
        || vis_frac_end <= vis_frac_start
    {
        return None;
    }
    let vis_start = vis_frac_start.clamp(0.0, 1.0);
    let vis_end = vis_frac_end.clamp(vis_start, 1.0);
    if vis_end <= vis_start {
        return None;
    }
    let loaded_bins = preview.bins.len().min(preview.total_bins);
    if loaded_bins == 0 {
        return None;
    }
    let total_columns = ((width * scale.max(1.0)).ceil() as usize).clamp(1, MAX_LOADING_COLUMNS);
    let mut column_peaks: Vec<[CachedPeak; 2]> = Vec::new();
    let span = vis_end - vis_start;
    let total_bins_f = preview.total_bins as f64;
    for col in 0..total_columns {
        let f0 = vis_start + span * (col as f64 / total_columns as f64);
        let f1 = vis_start + span * ((col + 1) as f64 / total_columns as f64);
        let b0 = ((f0 * total_bins_f).floor() as usize).min(preview.total_bins);
        // Never fabricate peaks past the last verified completed bin.
        if b0 >= loaded_bins {
            break;
        }
        let b1 = ((f1 * total_bins_f).ceil() as usize)
            .max(b0 + 1)
            .min(loaded_bins);
        let mut merged = preview.bins[b0];
        for peak in &preview.bins[b0 + 1..b1] {
            merged[0].min = merged[0].min.min(peak[0].min);
            merged[0].max = merged[0].max.max(peak[0].max);
            merged[1].min = merged[1].min.min(peak[1].min);
            merged[1].max = merged[1].max.max(peak[1].max);
        }
        column_peaks.push(merged);
    }
    if column_peaks.is_empty() {
        return None;
    }

    let loaded_columns = column_peaks.len();
    let single_lane = height < theme::WAVEFORM_STEREO_MIN_HEIGHT || preview.identical_channels;
    let lane_count = if single_lane { 1 } else { 2 };
    let origin_x = f32::from(bounds.origin.x);
    let origin_y = bounds.origin.y;
    let point_count = loaded_columns * 2;
    let guide_left = bounds.origin.x;
    let guide_right = px(origin_x + loaded_columns as f32 * width / total_columns as f32);

    let mut channels = Vec::with_capacity(lane_count);
    for lane in 0..lane_count {
        let band_height = if single_lane { height } else { height * 0.5 };
        let band_top = band_height * lane as f32;
        let center = band_top + band_height * 0.5;
        let amplitude = (band_height * 0.47).max(0.5);
        let mut maxima = Vec::with_capacity(point_count);
        let mut minima = Vec::with_capacity(point_count);
        for (col, peaks) in column_peaks.iter().enumerate() {
            let peak = if single_lane {
                CachedPeak {
                    min: peaks[0].min.min(peaks[1].min),
                    max: peaks[0].max.max(peaks[1].max),
                }
            } else {
                peaks[lane]
            };
            let (top, bottom) = peak_vertical_bounds_with_zoom(
                peak,
                center,
                amplitude,
                amplitude_scale,
                vertical_zoom,
            );
            for edge in [col, col + 1] {
                let x = origin_x + edge as f32 * width / total_columns as f32;
                maxima.push(point(px(x), origin_y + px(top)));
                minima.push(point(px(x), origin_y + px(bottom)));
            }
        }
        let has_area = maxima
            .iter()
            .zip(&minima)
            .any(|(top, bottom)| (f32::from(bottom.y - top.y)).abs() >= 0.5);
        let guide_y = origin_y + px(center);
        let channel = WaveformChannel::new(
            WaveformEnvelope {
                upper: &maxima,
                lower: &minima,
                mode: if has_area {
                    WaveformEnvelopeMode::Filled
                } else {
                    WaveformEnvelopeMode::Trace
                },
                trace_width: px(1.0),
                centerline: (guide_right > guide_left).then_some(WaveformStroke {
                    points: [point(guide_left, guide_y), point(guide_right, guide_y)],
                    width: px(1.0),
                }),
            },
            std::iter::empty(),
        )?;
        channels.push(channel);
    }

    let mut iter = channels.into_iter();
    let geometry = match (iter.next(), iter.next()) {
        (Some(first), Some(second)) => WaveformGeometry::stereo([first, second]),
        (Some(only), None) => WaveformGeometry::mono(only),
        _ => return None,
    };
    Some(LoadingWaveformGeometry {
        geometry,
        #[cfg(test)]
        loaded_columns,
        #[cfg(test)]
        total_columns,
        #[cfg(test)]
        visible_loaded_fraction: visible_loaded_fraction(preview, vis_start, vis_end),
    })
}

/// Shared by import and bounce overlays. Fractions refer to the full output,
/// even when the element covers just the visible part of a rendered prefix.
pub(in crate::editor) fn progressive_waveform_plot(
    preview: LoadingWaveformPreview,
    vis_frac_start: f64,
    vis_frac_end: f64,
    amplitude_scale: WaveformAmplitudeScale,
    vertical_zoom: WaveformVerticalZoom,
    active_theme: theme::ActiveTheme,
) -> Div {
    let colors = WaveformColors {
        waveform: theme::color_in(active_theme, Color::Waveform),
        inactive: theme::color_in(active_theme, Color::Muted),
        centerline: theme::color_in(active_theme, Color::Border),
        overrange: theme::color_in(active_theme, Color::Error),
    };
    waveform_plot_with_offset(
        move |viewport| {
            build_loading_waveform_geometry(
                &preview,
                vis_frac_start,
                vis_frac_end,
                viewport.bounds,
                viewport.scale,
                amplitude_scale,
                vertical_zoom,
            )
            .map(|geometry| (Arc::new(geometry), Point::default()))
        },
        colors,
        WaveformEmphasis::Uniform,
    )
}

pub(super) struct LoadingClipElementSpec<'a> {
    pub(super) left: f32,
    pub(super) width: f32,
    pub(super) name: &'a str,
    pub(super) preview: Option<LoadingWaveformPreview>,
    pub(super) vis_frac_start: f64,
    pub(super) vis_frac_end: f64,
    pub(super) amplitude_scale: WaveformAmplitudeScale,
    pub(super) vertical_zoom: WaveformVerticalZoom,
    pub(super) member_index: usize,
    pub(super) active_theme: theme::ActiveTheme,
}

/// Build the visual element for one loading audio clip inside a placeholder row
/// or target existing track, painting the real filling waveform as bins arrive.
pub(super) fn loading_clip_element(spec: LoadingClipElementSpec<'_>) -> Div {
    let LoadingClipElementSpec {
        left,
        width,
        name,
        preview,
        vis_frac_start,
        vis_frac_end,
        amplitude_scale,
        vertical_zoom,
        member_index,
        active_theme,
    } = spec;
    let loaded_frac = preview.as_ref().map_or(0.0, |p| {
        visible_loaded_fraction(p, vis_frac_start, vis_frac_end)
    });
    let accent = theme::color_in(active_theme, Color::Primary);
    let mut clip = div()
        .debug_selector(move || format!("import-loading-clip-{member_index}"))
        .absolute()
        .left(px(left))
        .top_0()
        .w(px(width))
        .h_full()
        .overflow_hidden()
        .border_1()
        .border_color(rgb(theme::color_in(active_theme, Color::Muted)))
        .bg(rgb(theme::color_in(active_theme, Color::Raised)));

    if loaded_frac > 0.0 {
        clip = clip.child(
            div()
                .debug_selector(move || format!("import-loading-fill-{member_index}"))
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(relative(loaded_frac))
                .bg(rgba((accent << 8) | 0x16)),
        );
    }

    if let Some(preview) = preview {
        let plot = progressive_waveform_plot(
            preview,
            vis_frac_start,
            vis_frac_end,
            amplitude_scale,
            vertical_zoom,
            active_theme,
        );
        clip = clip.child(clip_waveform_body(plot));
    }

    if loaded_frac > 0.0 && loaded_frac < 1.0 {
        clip = clip.child(
            div()
                .debug_selector(move || format!("import-loading-edge-{member_index}"))
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(loaded_frac))
                .w(px(1.0))
                .bg(rgba((accent << 8) | 0x99)),
        );
    }

    clip.child(
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(CLIP_NAME_HEIGHT))
            .px_1()
            .text_color(rgb(theme::color_in(active_theme, Color::Muted)))
            .text_xs()
            .truncate()
            .child(theme::text(name)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    fn make_preview(
        loaded_bins: usize,
        total_bins: usize,
        identical_channels: bool,
    ) -> LoadingWaveformPreview {
        let bins: Vec<[CachedPeak; 2]> = (0..loaded_bins)
            .map(|i| {
                let amp = 0.25 + 0.5 * ((i % 8) as f32 / 8.0);
                let left = CachedPeak {
                    min: -amp,
                    max: amp,
                };
                let right = if identical_channels {
                    left
                } else {
                    CachedPeak {
                        min: -amp * 0.5,
                        max: amp * 0.75,
                    }
                };
                [left, right]
            })
            .collect();
        LoadingWaveformPreview {
            member_index: 0,
            total_bins,
            total_frames: 48_000,
            bins: Arc::from(bins),
            identical_channels,
        }
    }

    #[test]
    fn prefix_projection_grows_0_50_100_without_fabricating_trailing_peaks() {
        let bounds = Bounds::new(point(px(10.0), px(20.0)), size(px(200.0), px(48.0)));

        // 0% loaded produces no geometry at all.
        let empty = make_preview(0, 100, true);
        assert_eq!(visible_loaded_fraction(&empty, 0.0, 1.0), 0.0);
        assert!(
            build_loading_waveform_geometry(
                &empty,
                0.0,
                1.0,
                bounds,
                1.0,
                WaveformAmplitudeScale::Linear,
                WaveformVerticalZoom::UNITY,
            )
            .is_none()
        );

        // 50% loaded emits strictly the left half (100 of 200 columns) and stops there.
        let half = make_preview(50, 100, false);
        let half_geom = build_loading_waveform_geometry(
            &half,
            0.0,
            1.0,
            bounds,
            1.0,
            WaveformAmplitudeScale::Linear,
            WaveformVerticalZoom::UNITY,
        )
        .expect("50% geometry");
        assert_eq!(half_geom.total_columns, 200);
        assert_eq!(half_geom.loaded_columns, 100);
        assert!((half_geom.visible_loaded_fraction - 0.5).abs() < 1e-6);
        // Stereo channels at height 48 >= WAVEFORM_STEREO_MIN_HEIGHT render 2 lanes.
        assert_eq!(half_geom.geometry.channels().len(), 2);
        for ch in half_geom.geometry.channels() {
            let [left, right] = ch.zero_guide().expect("centerline");
            assert_eq!(f32::from(left.x), 10.0);
            assert!((f32::from(right.x) - 110.0).abs() < 1e-4);
        }

        // 100% loaded covers all 200 columns; identical channels collapse to 1 lane.
        let full = make_preview(100, 100, true);
        let full_geom = build_loading_waveform_geometry(
            &full,
            0.0,
            1.0,
            bounds,
            1.0,
            WaveformAmplitudeScale::Decibel,
            WaveformVerticalZoom::DEFAULT_TOGGLE,
        )
        .expect("100% geometry");
        assert_eq!(full_geom.loaded_columns, 200);
        assert_eq!(full_geom.visible_loaded_fraction, 1.0);
        assert_eq!(full_geom.geometry.channels().len(), 1);
        let [left, right] = full_geom.geometry.channels()[0]
            .zero_guide()
            .expect("centerline");
        assert_eq!(f32::from(left.x), 10.0);
        assert!((f32::from(right.x) - 210.0).abs() < 1e-4);

        // Short height below WAVEFORM_STEREO_MIN_HEIGHT collapses stereo to 1 lane.
        let short_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(20.0)));
        let short_geom = build_loading_waveform_geometry(
            &half,
            0.0,
            1.0,
            short_bounds,
            1.0,
            WaveformAmplitudeScale::Linear,
            WaveformVerticalZoom::UNITY,
        )
        .expect("short stereo geometry");
        assert_eq!(short_geom.geometry.channels().len(), 1);
    }

    #[test]
    fn viewport_zoom_and_pan_slice_exact_visible_prefix_bins() {
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(48.0)));

        // 25% loaded, viewing right half [0.5..1.0] -> nothing visible yet.
        let quarter = make_preview(25, 100, true);
        assert_eq!(visible_loaded_fraction(&quarter, 0.5, 1.0), 0.0);
        assert!(
            build_loading_waveform_geometry(
                &quarter,
                0.5,
                1.0,
                bounds,
                1.0,
                WaveformAmplitudeScale::Linear,
                WaveformVerticalZoom::UNITY,
            )
            .is_none()
        );

        // 75% loaded, viewing right half [0.5..1.0] -> left 50% of viewport filled.
        let three_quarters = make_preview(75, 100, true);
        let geom = build_loading_waveform_geometry(
            &three_quarters,
            0.5,
            1.0,
            bounds,
            1.0,
            WaveformAmplitudeScale::Linear,
            WaveformVerticalZoom::UNITY,
        )
        .expect("sliced geometry");
        assert_eq!(geom.loaded_columns, 50);
        assert!((geom.visible_loaded_fraction - 0.5).abs() < 1e-6);

        // 75% loaded, viewing left half [0.0..0.5] -> 100% of viewport filled.
        let left_geom = build_loading_waveform_geometry(
            &three_quarters,
            0.0,
            0.5,
            bounds,
            1.0,
            WaveformAmplitudeScale::Linear,
            WaveformVerticalZoom::UNITY,
        )
        .expect("left slice geometry");
        assert_eq!(left_geom.loaded_columns, 100);
        assert_eq!(left_geom.visible_loaded_fraction, 1.0);
    }
}
