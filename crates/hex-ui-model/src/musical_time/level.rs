//! Musical level and on-screen prominence of timeline landmarks. Presentation
//! only: snapping and landmark positions never read these values.
use super::*;
use hex_project::MeterPoint;

/// Bars per emphasized group. Coarser groups repeat the same factor.
pub const BARS_PER_GROUP: u64 = 4;

/// Musical importance of one landmark, from faintest to strongest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum GridLevel {
    Subdivision,
    Beat,
    Bar,
    /// A bar starting a group of [`BARS_PER_GROUP`] bars, counted from the
    /// latest time signature change.
    BarGroup,
}

/// A landmark's level with the pixel distance between neighbors of its rank.
/// Consumers fade crowded ranks with this distance, so weight changes
/// gradually with zoom instead of jumping when the grid step changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridEmphasis {
    pub level: GridLevel,
    pub spacing_px: u32,
}

impl GridEmphasis {
    /// Keep the higher level when two landmarks share one frame.
    pub(super) fn stronger(self, other: Self) -> Self {
        if (other.level, other.spacing_px) > (self.level, self.spacing_px) {
            other
        } else {
            self
        }
    }

    /// Classify `offset` from its meter section's origin, in any raw unit
    /// shared with `beat` and `bar`.
    pub fn at(offset: i128, beat: u64, bar: u64, pixels_per_raw: f64) -> Self {
        let on = |span: u64| span > 0 && offset.rem_euclid(i128::from(span)) == 0;
        let (level, span) = if on(bar) {
            // Every coarser rank is four times wider. The section origin
            // belongs to all of them, so stop at a finite span.
            let mut span = bar;
            while let Some(next) = span
                .checked_mul(BARS_PER_GROUP)
                .filter(|next| *next <= bar.saturating_mul(MAX_GROUP_BARS) && on(*next))
            {
                span = next;
            }
            let level = if span == bar {
                GridLevel::Bar
            } else {
                GridLevel::BarGroup
            };
            (level, span)
        } else if on(beat) {
            (GridLevel::Beat, beat)
        } else {
            // Rank an off-beat by its own binary depth inside the beat.
            let mut span = beat / 2;
            while span > 1 && !on(span) {
                span /= 2;
            }
            (GridLevel::Subdivision, span.max(1))
        };
        let spacing = span as f64 * pixels_per_raw;
        Self {
            level,
            // Float casts saturate and map NaN to zero.
            spacing_px: spacing as u32,
        }
    }
}

const MAX_GROUP_BARS: u64 = 4_096;

/// Emphasis scale for one meter section, using the tempo at its origin so the
/// whole section keeps one even weight per rank.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SectionScale {
    origin: u64,
    beat: u64,
    bar: u64,
    pixels_per_raw: f64,
}

impl SectionScale {
    pub(crate) fn new(
        project: &Project,
        point: MeterPoint,
        viewport_frames: u64,
        pixel_width: f32,
    ) -> Self {
        let tempo = project.tempo_map().tempo_at(point.beat()).micro_bpm();
        let frames_per_quarter = f64::from(project.sample_rate()) * 60_000_000.0 / f64::from(tempo);
        let beat = 4 * BeatTime::ONE.raw() / u64::from(point.meter().denominator());
        Self {
            origin: point.beat().raw(),
            beat,
            bar: beat.saturating_mul(u64::from(point.meter().numerator())),
            pixels_per_raw: f64::from(pixel_width) * frames_per_quarter
                / viewport_frames.max(1) as f64
                / BeatTime::ONE.raw() as f64,
        }
    }

    pub(crate) fn emphasis(self, beat: BeatTime) -> GridEmphasis {
        self.emphasis_at(i128::from(beat.raw()) - i128::from(self.origin))
    }

    /// Emphasis at a signed raw offset from the section origin.
    pub(crate) fn emphasis_at(self, offset: i128) -> GridEmphasis {
        GridEmphasis::at(offset, self.beat, self.bar, self.pixels_per_raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landmarks_rank_by_musical_position_in_common_and_odd_meters() {
        use GridLevel::{Bar, BarGroup, Beat, Subdivision};
        for (beat, numerator) in [(16, 4), (16, 3), (8, 6), (8, 7)] {
            let bar = beat * numerator;
            let level = |offset: u64| GridEmphasis::at(offset.into(), beat, bar, 1.0).level;
            assert_eq!(level(0), BarGroup);
            assert_eq!(level(bar), Bar);
            assert_eq!(level(3 * bar), Bar);
            assert_eq!(level(4 * bar), BarGroup);
            assert_eq!(level(bar + beat), Beat);
            assert_eq!(level(2 * bar - beat), Beat);
            assert_eq!(level(bar + beat / 2), Subdivision);
            assert_eq!(
                GridEmphasis::at(-i128::from(bar), beat, bar, 1.0).level,
                Bar,
                "leading material before the origin follows the same bars"
            );
        }
    }

    #[test]
    fn coarser_ranks_keep_wider_spacing_and_extreme_values_stay_finite() {
        let spacing = |offset: i128| GridEmphasis::at(offset, 16, 64, 0.5).spacing_px;
        assert_eq!(spacing(4), 2);
        assert_eq!(spacing(8), 4);
        assert_eq!(spacing(16), 8);
        assert_eq!(spacing(64), 32);
        assert_eq!(spacing(4 * 64), 128);
        assert_eq!(spacing(16 * 64), 512);
        for scale in [f64::NAN, f64::INFINITY, f64::MAX, 0.0, -1.0] {
            let _ = GridEmphasis::at(i128::MAX, u64::MAX, u64::MAX, scale);
            let _ = GridEmphasis::at(0, 0, 0, scale);
        }
    }
}
