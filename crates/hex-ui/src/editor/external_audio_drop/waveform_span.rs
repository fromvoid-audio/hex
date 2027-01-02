//! Preserve the source scale when either edge of the drop ghost is clipped.
//! Convert before pixel rounding so subpixel clips still cover the whole file.
use std::ops::Range;

pub(super) fn span(x: f64, width: f64, viewport: f64, frames: u64) -> Option<Range<u64>> {
    if frames == 0 || width <= 0. || x >= viewport || x + width <= 0. {
        return None;
    }
    let source = |offset: f64| (offset / width).clamp(0., 1.) * frames as f64;
    let left = source(-x).floor() as u64;
    let right = source(viewport - x).ceil() as u64;
    (left < right).then_some(left..right)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_source_follows_the_ghost_through_viewport_edges() {
        assert_eq!(span(3.2, 60., 100., 48000), Some(0..48000));
        assert_eq!(span(-20., 80., 100., 48000), Some(12000..48000));
        assert_eq!(span(60., 80., 100., 48000), Some(0..24000));
        assert_eq!(span(-30., 200., 100., 48000), Some(7200..31200));
        assert_eq!(span(4., 0.1, 100., 2), Some(0..2));
        assert_eq!(span(100., 40., 100., 2000), None);
        assert_eq!(span(40., 40., 100., 0), None);
    }
}
