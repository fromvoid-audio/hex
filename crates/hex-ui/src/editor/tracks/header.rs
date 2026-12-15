//! Arrangement track row layout, track header controls, arm button and mixer strip.

mod controls;
#[cfg(test)]
pub(in crate::editor) use controls::{TRACK_GAIN_LANE_GLYPH, TRACK_RETURN_SENDS_GLYPH};
mod drag_previews;
mod row;
mod time_move_overlays;
mod trim_previews;

#[derive(Clone, Copy)]
struct RowOverlayTimeline<'a> {
    viewport: crate::editor::viewport::Viewport,
    viewport_end: u64,
    grid: &'a std::rc::Rc<[crate::editor::musical_time::GridLine]>,
    scale_factor: f32,
}

#[cfg(test)]
mod tests {
    use super::super::*;

    #[test]
    fn track_header_and_row_dimensions_remain_positive() {
        const { assert!(TRACK_ROW_HEIGHT > 0.0) };
        const { assert!(TRACK_HEADER_WIDTH >= 200.0) };
        assert_eq!(DEFAULT_TRACK_HEADER_WIDTH, TRACK_HEADER_WIDTH);
    }
}
