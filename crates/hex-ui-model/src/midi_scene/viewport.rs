//! Horizontal beat-viewport math and minimum-width hit-halo pixel bounds.

use super::geometry::NoteGeometry;

pub const MIN_HIT_WIDTH_PX: f32 = 4.0;

/// Zoom span stays finite relative to the source. The viewport origin is independent.
pub fn zoom_limit(length: u64) -> u64 {
    length
        .saturating_mul(4)
        .max(hex_project::BeatTime::ONE.raw() * 16)
}

pub fn fit_span(clip_length: u64, beat: u64) -> u64 {
    if clip_length > 0 {
        clip_length
    } else {
        (beat / 16).max(1)
    }
}

pub fn zoom_span(current: u64, clip_length: u64, beat: u64, inward: bool) -> u64 {
    let minimum = (beat / 16).max(1).min(clip_length.max(1));
    let bound = zoom_limit(clip_length).max(minimum);
    let current = current.max(minimum).min(bound);
    if inward {
        (current / 2).max(minimum)
    } else {
        current.saturating_mul(2).min(bound)
    }
}

/// Bounded wheel step in clip-local beat ticks, anchored at the pointer's beat.
/// Integer ratios retain precision at large source coordinates.
pub fn wheel_zoom(start: i128, span: u64, length: u64, anchor: i128, inward: bool) -> (i128, u64) {
    if length == 0 {
        return (0, 0);
    }
    let minimum = (hex_project::BeatTime::ONE.raw() / 16).max(1).min(length);
    let span = span.clamp(minimum, zoom_limit(length));
    let start = clamp_start(start, span);
    let anchor = anchor.clamp(start, start + i128::from(span));
    let next_span = if inward {
        ((u128::from(span) * 4 / 5) as u64).max(minimum)
    } else {
        (u128::from(span) * 5)
            .div_ceil(4)
            .min(u128::from(zoom_limit(length))) as u64
    };
    let offset = ((anchor - start) as u128 * u128::from(next_span) / u128::from(span)) as u64;
    (
        clamp_start(anchor - i128::from(offset), next_span),
        next_span,
    )
}

/// Blank navigation never grows authored data. Only the checked viewport end
/// limits its positive origin; rendering still visits a bounded grid and note set.
pub fn clamp_start(start: i128, span: u64) -> i128 {
    start.clamp(
        -i128::from(u64::MAX),
        i128::from(u64::MAX) - i128::from(span),
    )
}

pub fn pixel_bounds(note: NoteGeometry, width: f32) -> Option<(f32, f32)> {
    if !width.is_finite() || width <= 0.0 {
        return None;
    }
    let true_width = note.width * width;
    let hit_width = true_width.max(MIN_HIT_WIDTH_PX).min(width);
    let left = (note.x * width + (true_width - hit_width) / 2.0).max(0.0);
    Some((left, (left + hit_width).min(width)))
}

#[cfg(test)]
mod tests {
    use super::{clamp_start, fit_span, wheel_zoom, zoom_limit, zoom_span};
    use hex_project::BeatTime;

    #[test]
    fn wheel_zoom_preserves_anchor_and_bounds_at_small_and_large_coordinates() {
        let beat = BeatTime::ONE.raw();
        let (start, span) = wheel_zoom(
            i128::from(100 * beat),
            400 * beat,
            2000 * beat,
            i128::from(400 * beat),
            true,
        );
        assert_eq!((start, span), (i128::from(160 * beat), 320 * beat));
        assert_eq!((i128::from(400 * beat) - start) * 4, i128::from(span * 3));
        let mut view = (0, 4 * BeatTime::ONE.raw());
        for _ in 0..256 {
            view = wheel_zoom(view.0, view.1, 4 * BeatTime::ONE.raw(), 0, true);
        }
        assert_eq!(view, (0, BeatTime::ONE.raw() / 16));
        for _ in 0..256 {
            view = wheel_zoom(view.0, view.1, 4 * BeatTime::ONE.raw(), 0, false);
        }
        assert_eq!(view, (0, zoom_limit(4 * BeatTime::ONE.raw())));
        assert_eq!(wheel_zoom(0, 1, 1, 1, true), (0, 1));
        assert_eq!(wheel_zoom(0, 0, 0, 0, false), (0, 0));
        let view = wheel_zoom(
            i128::from(u64::MAX - 400),
            400,
            u64::MAX,
            i128::from(u64::MAX - 100),
            false,
        );
        assert!(view.1 > 0);
        assert!(view.0.checked_add(i128::from(view.1)).is_some());
    }

    #[test]
    fn zoom_span_is_bounded_but_horizontal_origin_only_has_numeric_limit() {
        let beat = BeatTime::ONE.raw();
        let length = 96 * beat;
        assert_eq!(fit_span(length, beat), 96 * beat);
        assert_eq!(zoom_span(4 * beat, length, beat, true), 2 * beat);
        assert_eq!(zoom_span(32 * beat, length, beat, false), 64 * beat);
        assert_eq!(zoom_span(128 * beat, length, beat, false), 256 * beat);
        assert_eq!(fit_span(256 * beat, beat), 256 * beat);
        assert_eq!(zoom_span(beat, length, beat, true), beat / 2);
        assert_eq!(zoom_span(beat / 8, length, beat, true), beat / 16);
        assert_eq!(fit_span(beat / 512, beat), beat / 512);
        assert_eq!(zoom_span(beat / 512, beat / 512, beat, true), beat / 512);
        assert_eq!(
            clamp_start(i128::from(100 * beat), 16 * beat),
            i128::from(100 * beat)
        );
        assert_eq!(
            clamp_start(i128::from(4 * beat), 4 * beat),
            i128::from(4 * beat)
        );
        assert_eq!(
            clamp_start(i128::from(1024 * beat), 4 * beat),
            i128::from(1024 * beat)
        );
        assert_eq!(
            clamp_start(i128::from(u64::MAX), 4 * beat),
            i128::from(u64::MAX - 4 * beat)
        );
        let view = wheel_zoom(
            i128::from(u64::MAX - 4 * beat),
            4 * beat,
            beat,
            i128::from(u64::MAX),
            false,
        );
        assert!(view.0.checked_add(i128::from(view.1)).is_some());
        assert!(view.0 > i128::from(1024 * beat));
    }

    #[test]
    fn signed_navigation_clamps_endpoints_and_preserves_zero_anchor() {
        let beat = BeatTime::ONE.raw();
        let start = -i128::from(beat * 3 / 2);
        let (next, span) = wheel_zoom(start, 4 * beat, 4 * beat, 0, true);
        // The source-zero anchor keeps its normalized pixel, to one Q32 tick.
        assert!(
            ((-next) * i128::from(4 * beat) - (-start) * i128::from(span)).abs()
                <= i128::from(4 * beat)
        );
        assert_eq!(clamp_start(i128::MIN, beat), -i128::from(u64::MAX));
        assert_eq!(clamp_start(i128::MAX, beat), i128::from(u64::MAX - beat));
    }
}
