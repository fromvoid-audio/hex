//! Finite view-only pitch coordinates for scene geometry and frame identity.
//! Fixed sub-semitone units give scene keys exact equality without float hashing.
use std::ops::Range;

const UNITS_PER_PITCH: u32 = 4096;
const MIDI_UNITS: u32 = 128 * UNITS_PER_PITCH;
const DEFAULT_ROW_HEIGHT: f64 = 16.0;
const MIN_ROW_HEIGHT: f64 = 10.0;
const MAX_ROW_HEIGHT: f64 = 48.0;
const MIN_VISIBLE_ROWS: f64 = 3.0;
const ZOOM_DOUBLING_PIXELS: f64 = 120.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PitchViewport {
    // Low and span are coordinates in the ordered set of enabled pitches.
    pitches: u128,
    low: u32,
    span: u32,
}
impl PitchViewport {
    pub const DEFAULT: Self = Self {
        pitches: u128::MAX,
        low: 48 * UNITS_PER_PITCH,
        span: 24 * UNITS_PER_PITCH,
    };

    /// Fit the active lanes, retaining empty space above very small kits.
    pub fn folded(pitches: u128, height: f32) -> Self {
        let rows = pitches.count_ones().max(1);
        let all = Self {
            pitches,
            low: 0,
            span: rows * UNITS_PER_PITCH,
        };
        all.resize_around(height, all.span(), 1.).unwrap_or(all)
    }
    pub fn pitches(self) -> u128 {
        self.pitches
    }

    fn max_low(self, span: u32) -> u32 {
        (self.pitches.count_ones() * UNITS_PER_PITCH).saturating_sub(span)
    }

    fn pitch_for_row(self, index: u32) -> Option<u8> {
        if index >= self.pitches.count_ones() {
            return None;
        }
        if self.pitches == u128::MAX {
            return Some(index as u8);
        }
        let mut bits = self.pitches;
        for _ in 0..index {
            bits &= bits - 1;
        }
        Some(bits.trailing_zeros() as u8)
    }
    fn row_for_pitch(self, pitch: u8) -> Option<u32> {
        let bit = 1u128.checked_shl(u32::from(pitch))?;
        (self.pitches & bit != 0).then(|| (self.pitches & (bit - 1)).count_ones())
    }
    fn rows(self) -> Range<u32> {
        self.low / UNITS_PER_PITCH..(self.low + self.span).div_ceil(UNITS_PER_PITCH)
    }

    /// First usable view of a clip, centered on the default pitch range.
    pub fn default_for_height(height: f32) -> Self {
        Self::DEFAULT
            .resize_around(height, f64::from(height) / DEFAULT_ROW_HEIGHT, 0.5)
            .unwrap_or(Self::DEFAULT)
    }

    /// Apply the manual bounds after the grid changes size. Note fit deliberately
    /// owns its wider view until manual zoom resumes.
    pub fn constrain_to_height(self, height: f32) -> Self {
        self.resize_around(height, self.span(), 0.5).unwrap_or(self)
    }

    /// Continuous zoom anchored in the note grid. Positive input increases
    /// the height of each row. Gesture callers pass displacement from capture.
    pub fn zoom_at(self, height: f32, fraction: f64, delta: f32) -> Option<Self> {
        if !delta.is_finite() || !(0.0..=1.0).contains(&fraction) {
            return None;
        }
        if delta == 0.0 {
            return Some(self);
        }
        let log_scale = (-f64::from(delta) / ZOOM_DOUBLING_PIXELS).clamp(-16.0, 16.0);
        self.resize_around(height, self.span() * log_scale.exp2(), fraction)
    }

    fn resize_around(self, height: f32, requested: f64, fraction: f64) -> Option<Self> {
        if !height.is_finite() || height <= 0.0 {
            return None;
        }
        let height = f64::from(height);
        let min_span = (height / MAX_ROW_HEIGHT).clamp(MIN_VISIBLE_ROWS, 128.0);
        let max_span = (height / MIN_ROW_HEIGHT)
            .min(f64::from(self.pitches.count_ones()))
            .max(min_span);
        let units = f64::from(UNITS_PER_PITCH);
        let span = (requested.clamp(min_span, max_span) * units).round() as u32;
        let anchor = f64::from(self.low) + (1.0 - fraction) * f64::from(self.span);
        let low = (anchor - (1.0 - fraction) * f64::from(span))
            .round()
            .clamp(0.0, f64::from(self.max_low(span))) as u32;
        Some(Self { low, span, ..self })
    }

    pub fn from_rows(low: u8, rows: u8) -> Option<Self> {
        Self::new(f64::from(low), f64::from(rows))
    }
    /// Quantize endpoints to 1/4096 semitone; reject collapsed/outside ranges.
    pub fn new(low: f64, span: f64) -> Option<Self> {
        if !low.is_finite() || !span.is_finite() || low < 0.0 || span <= 0.0 || low + span > 128.0 {
            return None;
        }
        let high = ((low + span) * f64::from(UNITS_PER_PITCH)).round() as u32;
        let low = (low * f64::from(UNITS_PER_PITCH)).round() as u32;
        let span = high.checked_sub(low)?;
        (span > 0 && high <= MIDI_UNITS).then_some(Self {
            low,
            span,
            ..Self::DEFAULT
        })
    }
    pub fn low(self) -> f64 {
        f64::from(self.low) / f64::from(UNITS_PER_PITCH)
    }
    pub fn span(self) -> f64 {
        f64::from(self.span) / f64::from(UNITS_PER_PITCH)
    }
    pub fn high(self) -> f64 {
        self.low() + self.span()
    }
    /// Translate by whole semitones while retaining fractional endpoints.
    /// Return whether the MIDI extent clamped the requested move.
    pub fn scroll_rows(self, rows: i16) -> (Self, bool) {
        let target = i64::from(self.low) + i64::from(rows) * i64::from(UNITS_PER_PITCH);
        let low = target.clamp(0, i64::from(self.max_low(self.span)));
        (
            Self {
                low: low as u32,
                ..self
            },
            low != target,
        )
    }
    /// Bounding pitch range for iteration. Folded gaps have no visible row.
    pub fn coverage(self) -> Range<u8> {
        let rows = self.rows();
        let Some(first) = self.pitch_for_row(rows.start) else {
            return 0..0;
        };
        let last = rows.end.min(self.pitches.count_ones()) - 1;
        first..self.pitch_for_row(last).unwrap_or(first) + 1
    }
    pub fn first_test_pitch(self) -> u8 {
        self.coverage().start
    }
    pub fn test_row_count(self) -> u8 {
        let rows = self.rows();
        (rows.end.min(self.pitches.count_ones()) - rows.start) as u8
    }
    pub fn contains(self, pitch: u8) -> bool {
        self.row_for_pitch(pitch)
            .is_some_and(|r| self.rows().contains(&r))
    }
    /// Unclipped normalized note top. Edge notes may be partially visible.
    pub fn note_top(self, pitch: u8) -> Option<f32> {
        let row = self.row_for_pitch(pitch)?;
        if !self.rows().contains(&row) {
            return None;
        }
        let top = i64::from(self.low + self.span) - i64::from((row + 1) * UNITS_PER_PITCH);
        Some(top as f32 / self.span as f32)
    }
    pub fn row_height_pixels(self, height: f32) -> Option<f32> {
        let pixels = height / self.span() as f32;
        (height.is_finite() && height > 0.0 && pixels.is_finite() && pixels > 0.0).then_some(pixels)
    }
    /// Visible normalized row bounds, including clipped edge cells.
    pub fn visible_row(self, pitch: u8) -> Option<(f32, f32)> {
        let top = self.note_top(pitch)?;
        Some((top.max(0.0), (top + 1.0 / self.span() as f32).min(1.0)))
    }
    pub fn pitch_at(self, fraction: f64) -> Option<u8> {
        if !(0.0..1.0).contains(&fraction) {
            return None;
        }
        let rows = self.rows();
        let index = self
            .floor_pitch(fraction)
            .clamp(f64::from(rows.start), f64::from(rows.end - 1)) as u32;
        self.pitch_for_row(index)
    }
    /// Hit only the half-open visible canvas.
    pub fn pitch_at_y(self, y: f32, height: f32) -> Option<u8> {
        if !height.is_finite() || height <= 0.0 || !(0.0..height).contains(&y) {
            return None;
        }
        self.pitch_at(f64::from(y) / f64::from(height))
    }
    /// A held drag may continue outside the canvas up to the MIDI edges.
    pub fn drag_pitch_at(self, fraction: f64) -> u8 {
        self.pitch_at(fraction).unwrap_or_else(|| {
            let last = self.pitches.count_ones().saturating_sub(1);
            let row = self.floor_pitch(fraction).clamp(0., f64::from(last)) as u32;
            self.pitch_for_row(row).unwrap_or(0)
        })
    }
    fn floor_pitch(self, fraction: f64) -> f64 {
        (self.high() - fraction * self.span()).ceil() - 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folded_rows_are_invertible_across_wide_gaps_and_midi_edges() {
        let mask = 1 | (1 << 36) | (1 << 71) | (1 << 127);
        let view = PitchViewport::folded(mask, 128.);
        assert_eq!(view.span(), 4.);
        assert_eq!(view.coverage(), 0..128);
        assert!(!view.contains(35));
        for (i, p) in [127, 71, 36, 0].into_iter().enumerate() {
            let y = (i as f64 + 0.5) / 4.;
            assert_eq!(view.pitch_at(y), Some(p));
            assert_eq!(view.note_top(p), Some(i as f32 / 4.));
        }
        assert_eq!(view.drag_pitch_at(-1.), 127);
        assert_eq!(view.drag_pitch_at(2.), 0);
        assert_ne!(
            view,
            PitchViewport::folded(mask ^ (1 << 36) ^ (1 << 37), 128.)
        );
        let small = PitchViewport::folded(1 << 106, 360.);
        assert_eq!(small.pitch_at(0.9), Some(106));
        assert_eq!(small.pitch_at(0.), None);
        assert_eq!(small.scroll_rows(1), (small, true));
        let empty = PitchViewport::folded(0, 320.);
        assert!(empty.coverage().is_empty());
        assert_eq!(empty.pitch_at(0.9), None);
        assert!(empty.note_top(0).is_none());
        let lanes = PitchViewport::folded(u128::MAX / 3, 120.);
        let zoom = lanes.zoom_at(120., 0.4, 101.).unwrap();
        assert_eq!(lanes.pitch_at(0.4), zoom.pitch_at(0.4));
        let shifted = zoom.scroll_rows(2).0;
        assert_eq!(shifted.pitch_at(0.4), zoom.pitch_at(0.4).map(|p| p + 4));
        for pitch in shifted.coverage().filter(|&p| shifted.contains(p)) {
            let (top, bottom) = shifted.visible_row(pitch).unwrap();
            assert_eq!(shifted.pitch_at(f64::from(top + bottom) * 0.5), Some(pitch));
        }
    }

    #[test]
    fn viewport_rejects_invalid_ranges_and_retains_exact_identity() {
        for (low, span) in [
            (f64::NAN, 12.0),
            (0.0, f64::INFINITY),
            (-1.0, 12.0),
            (0.0, 0.0),
            (127.0, 2.0),
            (128.0, 1.0),
            (0.0, 1e-10),
        ] {
            assert!(PitchViewport::new(low, span).is_none(), "{low}/{span}");
        }
        assert!(PitchViewport::from_rows(0, 128).is_some());
        assert!(PitchViewport::from_rows(127, 1).is_some());
        assert!(PitchViewport::from_rows(0, 0).is_none());
        let wide = PitchViewport::from_rows(0, 128).unwrap();
        for height in [f32::NAN, f32::INFINITY, 0.0, -1.0, f32::from_bits(1)] {
            assert_eq!(wide.row_height_pixels(height), None);
        }
        assert_eq!(
            PitchViewport::new(0.0, 1.0 / 4096.0)
                .unwrap()
                .row_height_pixels(f32::MAX),
            None
        );
        assert_ne!(
            PitchViewport::new(59.25, 12.5),
            PitchViewport::new(59.25 + 1.0 / 4096.0, 12.5)
        );
    }
    #[test]
    fn partial_rows_and_midi_edges_share_forward_inverse_geometry() {
        for (low, span) in [
            (0.0, 12.5),
            (59.25, 12.5),
            (115.5, 12.5),
            (127.75, 0.25),
            (0.25, 127.75),
        ] {
            let view = PitchViewport::new(low, span).unwrap();
            for pitch in view.coverage() {
                let (top, bottom) = view.visible_row(pitch).unwrap();
                let y = (top + bottom) * 120.0;
                assert_eq!(
                    view.pitch_at_y(y, 240.0),
                    Some(pitch),
                    "{view:?} pitch={pitch}"
                );
                assert_eq!(view.drag_pitch_at(f64::from(y) / 240.0), pitch);
            }
            assert_eq!(view.pitch_at(0.0), Some(view.coverage().end - 1));
            assert_eq!(view.pitch_at(1.0 - 1e-7), Some(view.coverage().start));
            assert_eq!(view.pitch_at(-0.01), None);
            assert_eq!(view.pitch_at(1.0), None);
            assert_eq!(view.pitch_at(f64::NAN), None);
            assert_eq!(view.pitch_at_y(240.0, 240.0), None);
            assert_eq!(view.pitch_at_y(f32::NAN, 240.0), None);
        }
    }
    #[test]
    fn bottom_fraction_rounding_stays_inside_visible_coverage() {
        let near_one = f64::from_bits(1.0_f64.to_bits() - 1);
        for (low, rows) in [(48, 24), (127, 1), (0, 128)] {
            let view = PitchViewport::from_rows(low, rows).unwrap();
            assert_eq!(view.pitch_at(near_one), Some(low));
            assert_eq!(view.pitch_at(1.0), None);
        }
    }
    #[test]
    fn whole_row_pan_preserves_fractional_span_until_midi_edges() {
        let view = PitchViewport::new(59.25, 12.5).unwrap();
        assert_eq!(
            view.scroll_rows(6),
            (PitchViewport::new(65.25, 12.5).unwrap(), false)
        );
        assert_eq!(
            view.scroll_rows(-128),
            (PitchViewport::new(0.0, 12.5).unwrap(), true)
        );
        assert_eq!(
            view.scroll_rows(128),
            (PitchViewport::new(115.5, 12.5).unwrap(), true)
        );
        assert_eq!(
            PitchViewport::DEFAULT.scroll_rows(-12).0,
            PitchViewport::from_rows(36, 24).unwrap()
        );
    }
    #[test]
    fn continuous_zoom_anchors_fractional_pitch_and_scales_with_grid_height() {
        for height in [56.0, 155.0, 420.0] {
            let view = PitchViewport::default_for_height(height);
            assert!((f64::from(height) / view.span() - 16.0).abs() < 0.01);
            for fraction in [0.0, 0.3, 0.5, 1.0] {
                let zoomed = view.zoom_at(height, fraction, 0.5).unwrap();
                assert!((0.0..1.0).contains(&(view.span() - zoomed.span())));
                let anchor = |pitch: PitchViewport| pitch.low() + (1.0 - fraction) * pitch.span();
                assert!((anchor(view) - anchor(zoomed)).abs() < 1.0 / 4096.0);
            }
            assert_eq!(view.zoom_at(height, 0.5, 0.0), Some(view));
            let closest = view.zoom_at(height, 0.5, f32::MAX).unwrap();
            let widest = view.zoom_at(height, 0.5, -f32::MAX).unwrap();
            assert!(closest.span() >= 3.0);
            assert!(f64::from(height) / closest.span() <= 48.01);
            assert!((f64::from(height) / widest.span() - 10.0).abs() < 0.01);
        }
        let full = PitchViewport::from_rows(0, 128).unwrap();
        assert_eq!(full.zoom_at(155.0, 0.5, 0.0), Some(full));
        assert_eq!(full.zoom_at(155.0, 0.5, f32::NAN), None);
        assert_eq!(full.zoom_at(155.0, -0.1, 2.0), None);
        assert_eq!(full.zoom_at(f32::INFINITY, 0.5, 2.0), None);
        let clamped = full.constrain_to_height(90.0);
        assert_eq!(clamped.span(), 9.0);
        assert_eq!(clamped.low() + clamped.span() / 2.0, 64.0);
    }
    #[test]
    fn integer_inputs_preserve_row_and_hit_mapping() {
        for low in 0..128_u8 {
            for rows in 1..=128 - low {
                let view = PitchViewport::from_rows(low, rows).unwrap();
                assert_eq!(view.coverage(), low..low + rows);
                assert_eq!(view.row_height_pixels(240.0), Some(240.0 / f32::from(rows)));
                for row in 0..rows {
                    let pitch = low + rows - 1 - row;
                    assert_eq!(
                        view.note_top(pitch).unwrap(),
                        f32::from(row) / f32::from(rows)
                    );
                    assert_eq!(
                        view.pitch_at((f64::from(row) + 0.5) / f64::from(rows)),
                        Some(pitch)
                    );
                }
            }
        }
    }
}
