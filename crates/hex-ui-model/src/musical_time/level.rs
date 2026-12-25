//! Musical level and on-screen prominence of timeline landmarks. Presentation
//! only: snapping and landmark positions never read these values.
use super::*;
use hex_project::{Meter, MeterPoint};

/// Bars per emphasized group. Coarser groups repeat the same factor.
pub const BARS_PER_GROUP: u64 = 4;

/// Musical importance of one landmark, from faintest to strongest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum GridLevel {
    /// Sixteenth of a beat and finer.
    FineDivision,
    EighthBeat,
    QuarterBeat,
    /// Half a beat, or a single pulse where the meter groups pulses into beats.
    HalfBeat,
    Beat,
    Bar,
    /// A bar starting a group of [`BARS_PER_GROUP`] bars, counted from the
    /// latest time signature change.
    BarGroup,
}

/// Beat structure of one meter in raw units.
///
/// Meters over eighths or shorter group their pulses into beats: threes when
/// the numerator is a multiple of three (6/8, 9/8, 12/8), otherwise pairs with
/// a final three when odd (5/8 is 2+3, 7/8 is 2+2+3). Meters over quarters or
/// longer, and bars of up to three pulses, count every pulse as a beat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BeatPattern {
    pulse: u64,
    pulses: u64,
    group: u64,
}

impl BeatPattern {
    fn new(meter: Meter) -> Self {
        let pulses = u64::from(meter.numerator());
        let group = match pulses {
            _ if meter.denominator() < 8 || pulses <= 3 => 1,
            _ if pulses.is_multiple_of(3) => 3,
            _ => 2,
        };
        Self {
            pulse: 4 * BeatTime::ONE.raw() / u64::from(meter.denominator()),
            pulses,
            group,
        }
    }

    fn bar(self) -> u64 {
        self.pulse.saturating_mul(self.pulses)
    }

    /// Whether the pulse at this index inside its bar starts a beat.
    fn starts_beat(self, index: u64) -> bool {
        // An odd bar of pairs ends with a group of three, so its last pulse
        // does not start another beat.
        index.is_multiple_of(self.group)
            && (index == 0 || index + 1 < self.pulses || self.group == 1)
    }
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
    /// shared with `beat` and `bar`. Every beat has equal weight.
    pub fn at(offset: i128, beat: u64, bar: u64, pixels_per_raw: f64) -> Self {
        let pattern = BeatPattern {
            pulse: beat,
            pulses: bar.checked_div(beat).unwrap_or(0),
            group: 1,
        };
        Self::in_pattern(offset, pattern, pixels_per_raw)
    }

    fn in_pattern(offset: i128, pattern: BeatPattern, pixels_per_raw: f64) -> Self {
        let bar = pattern.bar();
        let pulse = pattern.pulse;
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
        } else if on(pulse) {
            // `on(bar)` failed, so a zero bar only leaves the ungrouped case.
            let index = offset.rem_euclid(i128::from(bar.max(1))) as u64 / pulse;
            if pattern.starts_beat(index) {
                (GridLevel::Beat, pulse.saturating_mul(pattern.group))
            } else {
                (GridLevel::HalfBeat, pulse)
            }
        } else {
            // Rank an off-beat by its own binary depth inside the pulse. A
            // pulse that is only part of a beat already took the first step.
            let mut span = pulse / 2;
            let mut depth = if pattern.group > 1 { 2 } else { 1 };
            while span > 1 && !on(span) {
                span /= 2;
                depth += 1;
            }
            let level = match depth {
                1 => GridLevel::HalfBeat,
                2 => GridLevel::QuarterBeat,
                3 => GridLevel::EighthBeat,
                _ => GridLevel::FineDivision,
            };
            (level, span.max(1))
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
    pattern: BeatPattern,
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
        Self {
            origin: point.beat().raw(),
            pattern: BeatPattern::new(point.meter()),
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
        GridEmphasis::in_pattern(offset, self.pattern, self.pixels_per_raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landmarks_rank_by_musical_position_in_common_and_odd_meters() {
        use GridLevel::{Bar, BarGroup, Beat, HalfBeat};
        for (beat, numerator) in [(16, 4), (16, 3), (8, 6), (8, 7)] {
            let bar = beat * numerator;
            let level = |offset: u64| GridEmphasis::at(offset.into(), beat, bar, 1.0).level;
            assert_eq!(level(0), BarGroup);
            assert_eq!(level(bar), Bar);
            assert_eq!(level(3 * bar), Bar);
            assert_eq!(level(4 * bar), BarGroup);
            assert_eq!(level(bar + beat), Beat);
            assert_eq!(level(2 * bar - beat), Beat);
            assert_eq!(level(bar + beat / 2), HalfBeat);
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

    /// Weights of each eighth in one bar: `B` beat, `.` off-beat.
    fn beats(numerator: u8, denominator: u8) -> String {
        let pattern = BeatPattern::new(Meter::new(numerator, denominator).unwrap());
        (0..u64::from(numerator))
            .map(|index| {
                match GridEmphasis::in_pattern((index * pattern.pulse).into(), pattern, 1.0).level {
                    GridLevel::BarGroup | GridLevel::Beat => 'B',
                    GridLevel::HalfBeat => '.',
                    level => panic!("{numerator}/{denominator} pulse {index} is {level:?}"),
                }
            })
            .collect()
    }

    #[test]
    fn beats_follow_the_meter() {
        for (numerator, denominator, expected) in [
            (4, 4, "BBBB"),
            (3, 4, "BBB"),
            (5, 4, "BBBBB"),
            (3, 8, "BBB"),
            (5, 8, "B.B.."),
            (6, 8, "B..B.."),
            (7, 8, "B.B.B.."),
            (9, 8, "B..B..B.."),
            (12, 8, "B..B..B..B.."),
            (8, 8, "B.B.B.B."),
            (6, 16, "B..B.."),
        ] {
            assert_eq!(
                beats(numerator, denominator),
                expected,
                "{numerator}/{denominator}"
            );
        }
    }

    #[test]
    fn every_halving_of_a_beat_drops_one_level_and_half_the_spacing() {
        let at = |offset: i128| GridEmphasis::at(offset, 64, 256, 1.0);
        for (offset, level, spacing_px) in [
            (320, GridLevel::Beat, 64),
            (32, GridLevel::HalfBeat, 32),
            (48, GridLevel::QuarterBeat, 16),
            (8, GridLevel::EighthBeat, 8),
            (4, GridLevel::FineDivision, 4),
            (2, GridLevel::FineDivision, 2),
        ] {
            assert_eq!(at(offset), GridEmphasis { level, spacing_px }, "{offset}");
        }
        // One eighth of 7/8 is already half a beat, so its half is a quarter.
        let seven = BeatPattern::new(Meter::new(7, 8).unwrap());
        let level = |half_pulses: u64| {
            let offset = i128::from(half_pulses * seven.pulse / 2);
            GridEmphasis::in_pattern(offset, seven, 1.0).level
        };
        assert_eq!(level(2), GridLevel::HalfBeat);
        assert_eq!(level(1), GridLevel::QuarterBeat);
    }

    #[test]
    fn grid_line_levels_follow_meter_changes_inside_a_project() {
        use hex_project::{Command, Editor, TrackCommand};
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
        // One bar of 4/4, one of 5/4, one of 7/8, then 6/8 (in eighths).
        let changes = [(8, 5, 4), (18, 7, 8), (25, 6, 8)];
        for (eighths, numerator, denominator) in changes {
            editor
                .execute(Command::from(TrackCommand::SetMeterPoint {
                    beat: BeatTime::from_raw(eighths * BeatTime::ONE.raw() / 2),
                    meter: Meter::new(numerator, denominator).unwrap(),
                }))
                .unwrap();
        }
        let eighth = 12_000;
        let viewport = Viewport::fit(37 * eighth);
        let lines = grid_lines(editor.project(), viewport, 2_400.0, SnapGrid::Adaptive);
        let drawn: String = (0..37)
            .map(|index| {
                let line = lines.iter().find(|line| line.frame == index * eighth);
                match line.expect("every eighth is drawn").emphasis.level {
                    GridLevel::BarGroup | GridLevel::Bar => '|',
                    GridLevel::Beat => 'B',
                    GridLevel::HalfBeat => '.',
                    _ => '?',
                }
            })
            .collect();
        assert_eq!(drawn, "|.B.B.B.|.B.B.B.B.|.B.B..|..B..|..B..");
    }
}
