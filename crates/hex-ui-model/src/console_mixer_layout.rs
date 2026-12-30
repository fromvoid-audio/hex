//! Pure geometry and clamping math for the resizable Console mixer.
//!
//! Keeps vertical fader height bounds, section heights, and meter/fader travel
//! alignment testable without GPUI or audio/project services.

/// Leave 42 px between the peak readout and Pan at the shortest strip.
/// Two 15 px device rows, their gaps and the 6 px drop target need 40 px.
pub const MIN_FADER_HEIGHT: f32 = 140.0;
/// Default height of the Console fader/mixer section when first opened or reset.
pub const DEFAULT_FADER_HEIGHT: f32 = 176.0;
/// Maximum height of the Console fader/mixer section in logical pixels.
pub const MAX_FADER_HEIGHT: f32 = 480.0;
/// Thickness of the vertical splitter handle above the Console fader section.
pub const RESIZE_HANDLE_HEIGHT: f32 = 5.0;
/// Height of the toggleable Console track I/O section (`in` / `monitor` / `out`).
pub const IO_SECTION_HEIGHT: f32 = 64.0;
/// Track stop buttons between the scenes and the mixer.
pub const STOP_ROW_HEIGHT: f32 = 23.0;
/// Height of the toggleable Console return-sends dial band.
pub const SENDS_SECTION_HEIGHT: f32 = 54.0;
/// Bottom track identity color bar height.
pub const BOTTOM_COLOR_BAR_HEIGHT: f32 = 4.0;
/// Top padding inside the fader section above the readout row.
pub const FADER_SECTION_TOP_PAD: f32 = 4.0;
/// Bottom padding inside the fader section above the bottom color bar.
pub const FADER_SECTION_BOTTOM_PAD: f32 = 4.0;
/// Height of the editable volume / peak readout row at the top of the fader section.
pub const FADER_TOP_READOUT_HEIGHT: f32 = 16.0;
/// Vertical gap between the readout row and the fader/meter travel well.
pub const FADER_READOUT_GAP: f32 = 2.0;
/// Half-thumb inset reserved at both ends of vertical fader travel so the
/// triangular thumb aligns cleanly at `+6 dB` and `-inf` without clipping.
pub const FADER_TRAVEL_INSET: f32 = 5.0;
/// Minimum vertical space kept for Console scene rows above the mixer.
pub const MIN_SCENE_GRID_HEIGHT: f32 = 62.0;
/// Minimum width of a resizable Console track column in logical pixels.
pub const MIN_COLUMN_WIDTH: f32 = 96.0;
/// Default width of a Console track column when first opened or reset.
pub const DEFAULT_COLUMN_WIDTH: f32 = 148.0;
/// Maximum width of a resizable Console track column in logical pixels.
pub const MAX_COLUMN_WIDTH: f32 = 260.0;
/// Width below which Console mixer strips switch to compact internal spacing.
pub const COMPACT_COLUMN_WIDTH_THRESHOLD: f32 = 124.0;
/// Height of the Console horizontal track scrollbar strip.
pub const HORIZONTAL_SCROLLBAR_HEIGHT: f32 = 10.0;
/// Minimum visual width of the Console horizontal scrollbar thumb.
pub const MIN_SCROLLBAR_THUMB_WIDTH: f32 = 28.0;

/// Clamp a requested Console track column width against supported bounds.
pub fn clamp_column_width(requested: f32) -> f32 {
    if !requested.is_finite() {
        return DEFAULT_COLUMN_WIDTH;
    }
    requested.clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH)
}

/// Maximum horizontal scroll offset in logical pixels for regular Console tracks.
pub fn console_max_scroll_px(track_count: usize, column_width: f32, viewport_width: f32) -> f32 {
    if track_count == 0
        || !column_width.is_finite()
        || column_width <= 0.0
        || !viewport_width.is_finite()
        || viewport_width <= 0.0
    {
        return 0.0;
    }
    (track_count as f32 * column_width - viewport_width).max(0.0)
}

/// Convert a clamped pixel scroll offset into `(track_start, sub_column_px)`.
pub fn console_scroll_position(
    scroll_px: f32,
    column_width: f32,
    max_scroll_px: f32,
) -> (usize, f32) {
    if !column_width.is_finite()
        || column_width <= 0.0
        || !max_scroll_px.is_finite()
        || max_scroll_px <= 0.0
        || !scroll_px.is_finite()
    {
        return (0, 0.0);
    }
    let clamped = scroll_px.clamp(0.0, max_scroll_px);
    let track_start = (clamped / column_width).floor().max(0.0) as usize;
    let sub_px = (clamped - track_start as f32 * column_width)
        .max(0.0)
        .min((column_width - 0.001).max(0.0));
    let sub_px = if sub_px < 0.01 { 0.0 } else { sub_px };
    (track_start, sub_px)
}

/// Horizontal scrollbar thumb `(left, width)` in logical pixels within `track_width`.
pub fn console_scrollbar_thumb(
    scroll_px: f32,
    max_scroll_px: f32,
    total_width: f32,
    track_width: f32,
) -> Option<(f32, f32)> {
    if !scroll_px.is_finite()
        || !max_scroll_px.is_finite()
        || max_scroll_px <= 0.5
        || !total_width.is_finite()
        || total_width <= 0.0
        || !track_width.is_finite()
        || track_width <= 0.0
    {
        return None;
    }
    let visible_ratio = ((total_width - max_scroll_px) / total_width).clamp(0.0, 1.0);
    let thumb_width = (track_width * visible_ratio)
        .max(MIN_SCROLLBAR_THUMB_WIDTH)
        .min(track_width);
    let travel = (track_width - thumb_width).max(0.0);
    let ratio = (scroll_px / max_scroll_px).clamp(0.0, 1.0);
    Some((travel * ratio, thumb_width))
}

/// Convert a horizontal scrollbar thumb `left` offset back into a pixel scroll offset.
pub fn console_scroll_from_thumb_left(
    thumb_left: f32,
    thumb_width: f32,
    track_width: f32,
    max_scroll_px: f32,
) -> f32 {
    if !thumb_left.is_finite()
        || !thumb_width.is_finite()
        || !track_width.is_finite()
        || !max_scroll_px.is_finite()
        || max_scroll_px <= 0.0
    {
        return 0.0;
    }
    let travel = (track_width - thumb_width).max(0.0);
    if travel <= 0.0 {
        return 0.0;
    }
    ((thumb_left / travel).clamp(0.0, 1.0)) * max_scroll_px
}

/// Combined height of optional sections mounted above the fader resize splitter.
pub fn sections_above_fader_height(
    show_io: bool,
    show_sends: bool,
    visible_return_count: usize,
) -> f32 {
    let io = if show_io { IO_SECTION_HEIGHT } else { 0.0 };
    let sends = if show_sends && visible_return_count > 0 {
        SENDS_SECTION_HEIGHT
    } else {
        0.0
    };
    io + sends
}

/// Maximum fader section height permitted by the current Console body height.
pub fn max_fader_height_for_body(
    body_height: f32,
    header_height: f32,
    sections_above_fader: f32,
) -> f32 {
    if !body_height.is_finite() || !header_height.is_finite() || !sections_above_fader.is_finite() {
        return MAX_FADER_HEIGHT;
    }
    let reserved = header_height.max(0.0)
        + MIN_SCENE_GRID_HEIGHT
        + sections_above_fader.max(0.0)
        + RESIZE_HANDLE_HEIGHT;
    (body_height - reserved).clamp(MIN_FADER_HEIGHT, MAX_FADER_HEIGHT)
}

/// Height of the stop row, or zero where it would push the scenes or the mixer
/// below their minimum. Empty cells keep their own stop buttons. A body that
/// was not measured yet shows the row.
pub fn stop_row_height(body_height: f32, header_height: f32, sections_above_fader: f32) -> f32 {
    let needed = header_height
        + MIN_SCENE_GRID_HEIGHT
        + STOP_ROW_HEIGHT
        + sections_above_fader
        + RESIZE_HANDLE_HEIGHT
        + MIN_FADER_HEIGHT;
    if body_height > 0.0 && body_height < needed {
        0.0
    } else {
        STOP_ROW_HEIGHT
    }
}

/// Clamp a requested fader section height against global and optional viewport limits.
pub fn clamp_fader_height(requested: f32, max_available: Option<f32>) -> f32 {
    let upper = max_available
        .filter(|value| value.is_finite())
        .map_or(MAX_FADER_HEIGHT, |value| {
            value.clamp(MIN_FADER_HEIGHT, MAX_FADER_HEIGHT)
        });
    if !requested.is_finite() {
        return DEFAULT_FADER_HEIGHT.clamp(MIN_FADER_HEIGHT, upper);
    }
    requested.clamp(MIN_FADER_HEIGHT, upper)
}

/// Top offset from the fader section's content top (below `FADER_SECTION_TOP_PAD`)
/// to the top edge of the stereo meter and dB scale well, matching the vertical
/// fader's top travel limit.
pub const fn meter_top_offset() -> f32 {
    FADER_TOP_READOUT_HEIGHT + FADER_READOUT_GAP + FADER_TRAVEL_INSET
}

/// Exact stereo meter well height inside a fader section of `fader_section_height`,
/// aligned pixel-for-pixel with the vertical fader's travel span.
pub fn meter_travel_height(fader_section_height: f32) -> f32 {
    if !fader_section_height.is_finite() {
        return meter_travel_height(DEFAULT_FADER_HEIGHT);
    }
    let chrome = FADER_SECTION_TOP_PAD
        + FADER_TOP_READOUT_HEIGHT
        + FADER_READOUT_GAP
        + 2.0 * FADER_TRAVEL_INSET
        + FADER_SECTION_BOTTOM_PAD
        + BOTTOM_COLOR_BAR_HEIGHT;
    (fader_section_height - chrome).max(24.0)
}

/// Total vertical height occupied by the Console mixer area (optional I/O +
/// optional Sends + resize splitter + fader section).
pub fn total_mixer_height(
    show_io: bool,
    show_sends: bool,
    visible_return_count: usize,
    fader_section_height: f32,
) -> f32 {
    sections_above_fader_height(show_io, show_sends, visible_return_count)
        + RESIZE_HANDLE_HEIGHT
        + clamp_fader_height(fader_section_height, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stop_row_yields_before_scenes_or_mixer_lose_their_minimum() {
        let full = 28.0 + MIN_SCENE_GRID_HEIGHT + RESIZE_HANDLE_HEIGHT + MIN_FADER_HEIGHT;
        let fits = full + IO_SECTION_HEIGHT + STOP_ROW_HEIGHT;
        let row = |body| stop_row_height(body, 28.0, IO_SECTION_HEIGHT);
        assert_eq!(row(fits), STOP_ROW_HEIGHT);
        assert_eq!(row(fits - 1.0), 0.0);
        assert_eq!(row(0.0), STOP_ROW_HEIGHT);
        // The faders shrink to their minimum before the row goes.
        let sections = IO_SECTION_HEIGHT + row(fits);
        assert_eq!(
            max_fader_height_for_body(fits, 28.0, sections),
            MIN_FADER_HEIGHT
        );
    }

    #[test]
    fn clamp_fader_height_respects_bounds_and_non_finite_inputs() {
        assert_eq!(clamp_fader_height(10.0, None), MIN_FADER_HEIGHT);
        assert_eq!(clamp_fader_height(999.0, None), MAX_FADER_HEIGHT);
        assert_eq!(clamp_fader_height(240.0, None), 240.0);
        assert_eq!(clamp_fader_height(240.0, Some(200.0)), 200.0);
        assert_eq!(clamp_fader_height(240.0, Some(40.0)), MIN_FADER_HEIGHT);
        assert_eq!(clamp_fader_height(f32::NAN, None), DEFAULT_FADER_HEIGHT);
        assert_eq!(clamp_fader_height(f32::INFINITY, Some(150.0)), 150.0);
    }

    #[test]
    fn max_fader_height_preserves_scene_grid_and_sections() {
        let max = max_fader_height_for_body(400.0, 28.0, IO_SECTION_HEIGHT + SENDS_SECTION_HEIGHT);
        assert_eq!(
            max,
            (400.0
                - 28.0
                - MIN_SCENE_GRID_HEIGHT
                - IO_SECTION_HEIGHT
                - SENDS_SECTION_HEIGHT
                - RESIZE_HANDLE_HEIGHT)
                .clamp(MIN_FADER_HEIGHT, MAX_FADER_HEIGHT)
        );
        // Very short windows clamp safely to MIN_FADER_HEIGHT without underflow.
        assert_eq!(
            max_fader_height_for_body(120.0, 28.0, 120.0),
            MIN_FADER_HEIGHT
        );
        assert_eq!(
            max_fader_height_for_body(f32::NAN, 28.0, 0.0),
            MAX_FADER_HEIGHT
        );
    }

    #[test]
    fn meter_travel_height_grows_monotonically_with_fader_height() {
        let min_meter = meter_travel_height(MIN_FADER_HEIGHT);
        let default_meter = meter_travel_height(DEFAULT_FADER_HEIGHT);
        let max_meter = meter_travel_height(MAX_FADER_HEIGHT);
        assert!(min_meter >= 24.0);
        assert!(default_meter > min_meter);
        assert!(max_meter > default_meter);
        assert_eq!(
            default_meter - min_meter,
            DEFAULT_FADER_HEIGHT - MIN_FADER_HEIGHT
        );
    }

    #[test]
    fn sections_above_fader_only_count_sends_when_returns_exist() {
        assert_eq!(sections_above_fader_height(false, true, 0), 0.0);
        assert_eq!(
            sections_above_fader_height(false, true, 2),
            SENDS_SECTION_HEIGHT
        );
        assert_eq!(
            sections_above_fader_height(true, false, 2),
            IO_SECTION_HEIGHT
        );
        assert_eq!(
            sections_above_fader_height(true, true, 1),
            IO_SECTION_HEIGHT + SENDS_SECTION_HEIGHT
        );
    }

    #[test]
    fn clamp_column_width_respects_bounds_and_non_finite_inputs() {
        assert_eq!(clamp_column_width(20.0), MIN_COLUMN_WIDTH);
        assert_eq!(clamp_column_width(999.0), MAX_COLUMN_WIDTH);
        assert_eq!(clamp_column_width(120.0), 120.0);
        assert_eq!(clamp_column_width(f32::NAN), DEFAULT_COLUMN_WIDTH);
        assert_eq!(clamp_column_width(f32::INFINITY), DEFAULT_COLUMN_WIDTH);
    }

    #[test]
    fn horizontal_scroll_position_and_scrollbar_thumb_roundtrip() {
        let max_scroll = console_max_scroll_px(20, 100.0, 550.0);
        assert_eq!(max_scroll, 1450.0);
        assert_eq!(console_max_scroll_px(4, 100.0, 550.0), 0.0);
        assert_eq!(console_scroll_position(-50.0, 100.0, max_scroll), (0, 0.0));
        assert_eq!(console_scroll_position(240.0, 100.0, max_scroll), (2, 40.0));
        assert_eq!(
            console_scroll_position(9999.0, 100.0, max_scroll),
            (14, 50.0)
        );
        let (left, width) = console_scrollbar_thumb(725.0, max_scroll, 2000.0, 550.0).unwrap();
        assert!((MIN_SCROLLBAR_THUMB_WIDTH..550.0).contains(&width));
        let roundtrip = console_scroll_from_thumb_left(left, width, 550.0, max_scroll);
        assert!((roundtrip - 725.0).abs() < 0.01);
        assert!(console_scrollbar_thumb(0.0, 0.0, 400.0, 550.0).is_none());
    }
}
