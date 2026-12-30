//! Display-only geometry for control-prepared Arrangement note samples.
//! Source projection and tempo conversion never run here.

/// A one-pitch clip draws its notes one third of the body tall, centred.
const MIN_FIT_ROWS: u8 = 3;

/// Vertical zoom of an Arrangement MIDI thumbnail onto the pitches its clip
/// actually uses: a wide range draws thin notes, a single pitch
/// draws thick ones. Derive it from the clip's whole prepared samples, not the
/// visible crop, so the zoom stays put while scrolling and during gestures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PitchFit {
    low: u8,
    rows: u8,
}

impl PitchFit {
    pub fn from_pitches(pitches: impl IntoIterator<Item = u8>) -> Self {
        let mut used: Option<(u8, u8)> = None;
        for pitch in pitches.into_iter().filter(|pitch| *pitch <= 127) {
            used = Some(used.map_or((pitch, pitch), |(low, high)| {
                (low.min(pitch), high.max(pitch))
            }));
        }
        let Some((low, high)) = used else {
            return Self { low: 0, rows: 128 };
        };
        let span = high - low + 1;
        let rows = span.max(MIN_FIT_ROWS);
        // Centre a short range, keeping every row inside 0..=127.
        let low = low.saturating_sub((rows - span) / 2).min(128 - rows);
        Self { low, rows }
    }

    /// Top and height of `pitch`'s row as fractions of the note body.
    fn row(self, pitch: u8) -> Option<(f32, f32)> {
        let index = pitch
            .checked_sub(self.low)
            .filter(|index| *index < self.rows)?;
        let rows = f32::from(self.rows);
        Some((f32::from(self.rows - 1 - index) / rows, 1.0 / rows))
    }
}

/// Note rectangle top and height in body pixels, with a 1px gap between rows
/// once rows are tall enough and a 1px minimum for dense ranges.
pub fn note_rows(fit: PitchFit, pitch: u8, body_height: f32) -> Option<(f32, f32)> {
    let (top, height) = fit.row(pitch)?;
    let row = height * body_height;
    let gap = if row >= 4.0 { 1.0 } else { 0.0 };
    Some((top * body_height, (row - gap).max(1.0)))
}

/// Snap display samples to physical pixels (`[left, top, width, height]`) just
/// as the former layout leaves did. The enclosing body still clips notes below
/// the clip name and at edges.
pub fn snapped_note_rect(
    bounds: [f32; 4],
    x: f32,
    width: f32,
    pitch: u8,
    fit: PitchFit,
    scale: f32,
) -> Option<[f32; 4]> {
    let [left, top, body_width, body_height] = bounds;
    if ![left, top, body_width, body_height, x, width, scale]
        .iter()
        .all(|v| v.is_finite())
        || body_width <= 0.0
        || body_height <= 0.0
        || scale <= 0.0
        || !(0.0..1.0).contains(&x)
        || width <= 0.0
        || x + width > 1.0
        || pitch > 127
    {
        return None;
    }
    let (row_top, row_height) = note_rows(fit, pitch, body_height)?;
    let snap = |value: f32| (value * scale).round() / scale;
    let start = snap(left + x * body_width);
    let end = snap(left + (x + width) * body_width);
    let y = snap(top + row_top);
    let bottom = snap(top + row_top + row_height).max(y + 1.0 / scale);
    if ![start, end, y, bottom].iter().all(|v| v.is_finite()) || end <= start {
        return None;
    }
    Some([start, y, end - start, bottom - y])
}

/// Fewest device pixels between two onsets, and widest gate in pixels that
/// still merges with a touching neighbour: below it a gap would hide more ink
/// than it separates.
pub const MIN_SEPARATED_PIXELS: u8 = 3;

/// Right edge of a note that starts at `left` when the next note of its row
/// starts at `next_left`, all in device pixels: one clear pixel stays between
/// them wherever both have room. A wider existing gap is unchanged.
pub fn separated_right(left: f64, right: f64, next_left: f64) -> f64 {
    if next_left - left >= f64::from(MIN_SEPARATED_PIXELS) {
        right.min(next_left - 1.0)
    } else {
        right
    }
}

pub fn note_shape(
    frame_start: u64,
    frame_gate_end: u64,
    pitch: u8,
    visible_start: u64,
    visible_end: u64,
) -> Option<(f32, f32, u8)> {
    if visible_end <= visible_start || frame_gate_end <= frame_start || pitch > 127 {
        return None;
    }
    let start = frame_start.max(visible_start);
    let end = frame_gate_end.min(visible_end);
    if end <= start {
        return None;
    }
    let span = (visible_end - visible_start) as f64;
    // Preserve a positive display sliver when a huge frame range rounds x to 1.
    let x =
        (((start - visible_start) as f64 / span) as f32).min(f32::from_bits(1.0_f32.to_bits() - 1));
    let width = (((end - start) as f64 / span) as f32)
        .max(0.005)
        .min(1.0 - x);
    Some((x, width, pitch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_display_geometry_never_reaches_the_scene() {
        let bounds = [1.0, 2.0, 100.0, 50.0];
        let full = PitchFit::from_pitches([0, 127]);
        assert!(snapped_note_rect(bounds, 0.1, 0.2, 60, full, 2.0).is_some());
        for (x, width, pitch, scale) in [
            (f32::NAN, 0.2, 60, 2.0),
            (0.1, f32::INFINITY, 60, 2.0),
            (0.9, 0.2, 60, 2.0),
            (-0.1, 0.2, 60, 2.0),
            (0.1, 0.0, 60, 2.0),
            (0.1, 0.2, 128, 2.0),
            (0.1, 0.2, 60, 0.0),
            (0.1, 0.2, 60, f32::NAN),
        ] {
            assert!(snapped_note_rect(bounds, x, width, pitch, full, scale).is_none());
        }
    }

    #[test]
    fn touching_notes_give_up_one_device_pixel_where_there_is_room() {
        assert_eq!(separated_right(0.0, 10.0, 10.0), 9.0);
        // A minimum-width note does not cover the next one.
        assert_eq!(separated_right(0.0, 10.0, 4.0), 3.0);
        assert_eq!(separated_right(0.0, 3.0, 3.0), 2.0);
        // Existing gaps stay, and dense notes stay solid.
        assert_eq!(separated_right(0.0, 9.0, 10.0), 9.0);
        assert_eq!(separated_right(0.0, 6.0, 10.0), 6.0);
        assert_eq!(separated_right(0.0, 2.0, 2.0), 2.0);
    }

    #[test]
    fn pitch_fit_zooms_rows_to_the_used_range() {
        let height = |fit: PitchFit, pitch| note_rows(fit, pitch, 30.0).unwrap().1;
        // A single pitch fills a centred third of the body.
        let single = PitchFit::from_pitches([60, 60]);
        assert_eq!(note_rows(single, 60, 30.0), Some((10.0, 9.0)));
        assert_eq!(note_rows(single, 72, 30.0), None);
        // An octave is thinner; the full keyboard bottoms out at 1px.
        let octave = PitchFit::from_pitches([60, 72]);
        assert!(height(octave, 60) < height(single, 60));
        assert_eq!(note_rows(octave, 72, 26.0).map(|(top, _)| top), Some(0.0));
        assert_eq!(height(PitchFit::from_pitches([0, 127]), 64), 1.0);
        // Highest pitch on top, lowest at the bottom, short ranges stay inside MIDI.
        let (top, row) = note_rows(octave, 60, 26.0).unwrap();
        assert!((top + row - 26.0).abs() < 1e-3);
        for edge in [0, 127] {
            let fit = PitchFit::from_pitches([edge]);
            assert!(note_rows(fit, edge, 30.0).is_some());
        }
        // No notes keeps the full-range scale.
        assert_eq!(PitchFit::from_pitches([]), PitchFit::from_pitches([0, 127]));
    }

    #[test]
    fn cropped_view_uses_visible_clip_coordinates_and_excludes_hidden_notes() {
        assert_eq!(note_shape(90, 120, 60, 100, 200), Some((0.0, 0.2, 60)));
        assert_eq!(note_shape(175, 225, 62, 100, 200), Some((0.75, 0.25, 62)));
        assert_eq!(note_shape(0, 100, 60, 100, 200), None);
        assert_eq!(note_shape(200, 220, 60, 100, 200), None);
    }

    #[test]
    fn tiny_samples_at_large_endpoints_stay_positive_and_inside_the_clip() {
        let (x, width, _) = note_shape(u64::MAX - 1, u64::MAX, 127, 0, u64::MAX).unwrap();
        assert!(x.is_finite() && width.is_finite());
        assert!((0.0..1.0).contains(&x) && width > 0.0 && x + width <= 1.0);
        assert_eq!(note_shape(10, 10, 60, 0, 20), None);
        assert_eq!(note_shape(0, 10, 128, 0, 20), None);
        assert_eq!(note_shape(0, 10, 60, 10, 10), None);
    }
}
