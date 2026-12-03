//! Transient musical input quantization. UI resolves adaptive steps before async
//! work; recordings and imports retain this immutable control-side snapshot.
//! This is not saved project state or a launch scheduler. The forward lookup
//! also serves the live monitor at publication and performs no allocation.
use super::{BeatTime, MAX_METER_POINTS, MeterMap, TempoMap};
use crate::Invalid;

/// One shared input policy; adaptive density/layout remains a UI responsibility.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputQuantization {
    #[default]
    Off,
    Quarter,
    Eighth,
    Sixteenth,
    Adaptive,
}
impl InputQuantization {
    pub const CHOICES: [Self; 5] = [
        Self::Off,
        Self::Quarter,
        Self::Eighth,
        Self::Sixteenth,
        Self::Adaptive,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Quarter => "1/4",
            Self::Eighth => "1/8",
            Self::Sixteenth => "1/16",
            Self::Adaptive => "adaptive",
        }
    }
    pub fn fixed_step(self) -> Option<BeatTime> {
        match self {
            Self::Quarter => Some(BeatTime::ONE),
            Self::Eighth => Some(BeatTime::from_raw(BeatTime::ONE.raw() / 2)),
            Self::Sixteenth => Some(BeatTime::from_raw(BeatTime::ONE.raw() / 4)),
            Self::Off | Self::Adaptive => None,
        }
    }
}

/// Landmarks begin at a meter origin and stop strictly before its next marker.
/// A meter change is itself the next segment's first landmark. Ties move later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MusicalGridSegment {
    origin: BeatTime,
    end: Option<BeatTime>,
    step: BeatTime,
}
impl MusicalGridSegment {
    pub fn new(origin: BeatTime, end: Option<BeatTime>, step: BeatTime) -> Result<Self, Invalid> {
        if step.raw() == 0 || end.is_some_and(|end| end <= origin) {
            return Err(Invalid(
                "musical grid segment must have positive step and extent",
            ));
        }
        Ok(Self { origin, end, step })
    }
    pub fn nearest(self, beat: BeatTime) -> Option<BeatTime> {
        let lower = beat.raw().saturating_sub(self.origin.raw()) / self.step.raw();
        [Some(lower), lower.checked_add(1)]
            .into_iter()
            .flatten()
            .filter_map(|index| {
                self.origin
                    .raw()
                    .checked_add(index.checked_mul(self.step.raw())?)
            })
            .filter(|raw| self.end.is_none_or(|end| *raw < end.raw()))
            .min_by_key(|raw| (raw.abs_diff(beat.raw()), u64::MAX - *raw))
            .map(BeatTime::from_raw)
    }
}

/// A bounded resolved grid, independent of later UI zoom, density and mode.
/// Empty segments mean off and preserve frame timing without a beat round trip.
/// Optional painted landmarks preserve the arranger's dense-meter fallback.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedInputGrid {
    segments: Vec<MusicalGridSegment>,
    visible: Option<VisibleLandmarks>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct VisibleLandmarks {
    start: u64,
    end: u64,
    beats: Vec<BeatTime>,
}
impl ResolvedInputGrid {
    pub fn off() -> Self {
        Self::default()
    }
    pub fn is_off(&self) -> bool {
        self.segments.is_empty()
    }
    pub fn new(segments: Vec<MusicalGridSegment>) -> Result<Self, Invalid> {
        if segments.is_empty()
            || segments.len() > MAX_METER_POINTS
            || segments[0].origin != BeatTime::ZERO
            || segments.last().is_some_and(|last| last.end.is_some())
            || segments
                .windows(2)
                .any(|pair| pair[0].end != Some(pair[1].origin))
        {
            return Err(Invalid(
                "resolved input grid requires a bounded complete meter partition",
            ));
        }
        Ok(Self {
            segments,
            visible: None,
        })
    }
    pub fn fixed(meter: &MeterMap, step: BeatTime) -> Result<Self, Invalid> {
        let points = meter.points();
        let mut segments = Vec::new();
        segments
            .try_reserve_exact(points.len())
            .map_err(|_| Invalid("could not reserve input grid"))?;
        for (index, point) in points.iter().enumerate() {
            segments.push(MusicalGridSegment::new(
                point.beat(),
                points.get(index + 1).map(|p| p.beat()),
                step,
            )?);
        }
        Self::new(segments)
    }
    pub fn with_visible_landmarks(
        mut self,
        start: u64,
        end: u64,
        beats: Vec<BeatTime>,
    ) -> Result<Self, Invalid> {
        if self.is_off()
            || start >= end
            || beats.is_empty()
            || beats.len() > 256
            || beats.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(Invalid(
                "resolved visible input grid has invalid bounds or landmarks",
            ));
        }
        self.visible = Some(VisibleLandmarks { start, end, beats });
        Ok(self)
    }
    pub fn snap_beat(&self, tempo: &TempoMap, beat: BeatTime) -> Result<BeatTime, Invalid> {
        if self.is_off() {
            return Ok(beat);
        }
        let current = self
            .segments
            .partition_point(|segment| segment.origin <= beat)
            .saturating_sub(1);
        let first = current.saturating_sub(1);
        let last = current.saturating_add(2).min(self.segments.len());
        let candidate = self.segments[first..last]
            .iter()
            .filter_map(|segment| segment.nearest(beat))
            .min_by_key(|candidate| {
                (
                    candidate.raw().abs_diff(beat.raw()),
                    u64::MAX - candidate.raw(),
                )
            })
            .ok_or(Invalid("input grid has no representable landmark"))?;
        if let Some(visible) = &self.visible
            && (visible.start..visible.end).contains(&tempo.beat_to_frame(candidate)?)
        {
            if let [only] = visible.beats.as_slice() {
                return Ok(*only);
            }
            let upper = visible.beats.partition_point(|landmark| *landmark < beat);
            let start = upper.saturating_sub(1);
            let end = (upper + 1).min(visible.beats.len());
            return visible.beats[start..end]
                .iter()
                .copied()
                .min_by_key(|candidate| {
                    (
                        candidate.raw().abs_diff(beat.raw()),
                        u64::MAX - candidate.raw(),
                    )
                })
                .ok_or(Invalid("visible input grid is empty"));
        }
        Ok(candidate)
    }
    pub fn snap_frame(&self, tempo: &TempoMap, frame: u64) -> Result<u64, Invalid> {
        if self.is_off() {
            return Ok(frame);
        }
        tempo.beat_to_frame(self.snap_beat(tempo, tempo.frame_to_beat(frame)?)?)
    }

    /// Find the first usable landmark at or after an output frame. Unlike
    /// authored input snapping, live monitoring cannot play into the past.
    pub fn next_frame(&self, tempo: &TempoMap, frame: u64) -> Result<u64, Invalid> {
        if self.is_off() {
            return Ok(frame);
        }
        let candidate = self.next_segment_frame(tempo, frame)?;
        let Some(visible) = &self.visible else {
            return Ok(candidate);
        };
        if candidate < visible.start || frame >= visible.end {
            return Ok(candidate);
        }
        // Find the earliest beat rounding to the threshold frame, including
        // earlier landmarks that share that frame with a tempo change.
        let threshold = tempo.beat_lower_bound_for_frame(frame.max(visible.start))?;
        let index = visible
            .beats
            .partition_point(|beat| u128::from(beat.raw()) < threshold);
        if let Some(&beat) = visible.beats.get(index) {
            let candidate = tempo.beat_to_frame(beat)?;
            if candidate < visible.end {
                return Ok(candidate);
            }
        }
        self.next_segment_frame(tempo, visible.end)
    }

    fn next_segment_frame(&self, tempo: &TempoMap, threshold: u64) -> Result<u64, Invalid> {
        let beat = tempo.frame_to_beat(threshold)?;
        let current = self
            .segments
            .partition_point(|segment| segment.origin <= beat)
            .saturating_sub(1);
        for segment in &self.segments[current..current.saturating_add(2).min(self.segments.len())] {
            let index = beat.raw().saturating_sub(segment.origin.raw()) / segment.step.raw();
            for step in [Some(index), index.checked_add(1)].into_iter().flatten() {
                let Some(raw) = step
                    .checked_mul(segment.step.raw())
                    .and_then(|offset| segment.origin.raw().checked_add(offset))
                else {
                    continue;
                };
                if segment.end.is_some_and(|end| raw >= end.raw()) {
                    break;
                }
                let candidate = tempo.beat_to_frame(BeatTime::from_raw(raw))?;
                if candidate >= threshold {
                    return Ok(candidate);
                }
            }
        }
        Err(Invalid("input grid has no future representable landmark"))
    }

    /// Actual heap custody, excluding the inline value already charged by its owner.
    pub fn retained_bytes(&self) -> Option<usize> {
        self.segments
            .capacity()
            .checked_mul(std::mem::size_of::<MusicalGridSegment>())?
            .checked_add(
                self.visible
                    .as_ref()
                    .map_or(0, |visible| visible.beats.capacity())
                    .checked_mul(std::mem::size_of::<BeatTime>())?,
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Meter, MeterPoint};
    #[test]
    fn visible_nearest_matches_all_landmarks_and_uses_the_canonical_window() {
        let tempo = TempoMap::constant(44_100, super::super::Tempo::DEFAULT).unwrap();
        let beat = |ticks| BeatTime::from_ratio(ticks, 32).unwrap();
        let marks = [3, 5, 13, 14, 22, 40].map(beat);
        let base = ResolvedInputGrid::new(vec![
            MusicalGridSegment::new(BeatTime::ZERO, None, beat(4)).unwrap(),
        ])
        .unwrap();
        let start = tempo.beat_to_frame(beat(4)).unwrap();
        let end = tempo.beat_to_frame(beat(48)).unwrap();
        let grid = base
            .clone()
            .with_visible_landmarks(start, end, marks.to_vec())
            .unwrap();
        for input in 0..=50 {
            let input = beat(input);
            let canonical = base.snap_beat(&tempo, input).unwrap();
            let expected = if (start..end).contains(&tempo.beat_to_frame(canonical).unwrap()) {
                *marks
                    .iter()
                    .min_by_key(|mark| (mark.raw().abs_diff(input.raw()), u64::MAX - mark.raw()))
                    .unwrap()
            } else {
                canonical
            };
            assert_eq!(grid.snap_beat(&tempo, input).unwrap(), expected);
        }
    }

    #[test]
    fn nearest_meter_landmarks_include_fragmentary_seams_and_forward_ties() {
        let meter = MeterMap::new(vec![
            MeterPoint::new(BeatTime::ZERO, Meter::COMMON_TIME),
            MeterPoint::new(
                BeatTime::from_ratio(5, 8).unwrap(),
                Meter::new(7, 8).unwrap(),
            ),
        ])
        .unwrap();
        let grid = ResolvedInputGrid::fixed(&meter, BeatTime::from_ratio(1, 2).unwrap()).unwrap();
        let tempo = TempoMap::constant(48_000, super::super::Tempo::DEFAULT).unwrap();
        for (input, expected) in [(3, 4), (4, 4), (5, 5), (6, 5), (7, 9), (8, 9)] {
            assert_eq!(
                grid.snap_beat(&tempo, BeatTime::from_ratio(input, 8).unwrap())
                    .unwrap(),
                BeatTime::from_ratio(expected, 8).unwrap()
            );
        }
        assert_eq!(
            ResolvedInputGrid::off().snap_frame(&tempo, 12_345).unwrap(),
            12_345
        );
    }
    #[test]
    fn forward_monitor_grid_preserves_nearest_authored_placement() {
        let tempo = TempoMap::constant(48_000, super::super::Tempo::DEFAULT).unwrap();
        let meter = MeterMap::new(vec![
            MeterPoint::new(BeatTime::ZERO, Meter::COMMON_TIME),
            MeterPoint::new(BeatTime::from_ratio(5, 4).unwrap(), Meter::COMMON_TIME),
        ])
        .unwrap();
        let grid = ResolvedInputGrid::fixed(&meter, BeatTime::ONE).unwrap();
        assert_eq!(grid.snap_frame(&tempo, 25_000).unwrap(), 24_000);
        assert_eq!(grid.next_frame(&tempo, 24_000).unwrap(), 24_000);
        assert_eq!(grid.next_frame(&tempo, 25_000).unwrap(), 30_000);
        assert_eq!(grid.next_frame(&tempo, 30_001).unwrap(), 54_000);
        assert_eq!(
            ResolvedInputGrid::off().next_frame(&tempo, 25_000).unwrap(),
            25_000
        );
        let adaptive = grid
            .with_visible_landmarks(0, 42_000, vec![BeatTime::ZERO, BeatTime::ONE])
            .unwrap();
        assert_eq!(adaptive.next_frame(&tempo, 24_001).unwrap(), 54_000);
    }
    #[test]
    fn visible_forward_grid_uses_the_first_rounded_frame_inside_its_window() {
        use crate::{Tempo, TempoPoint};

        let seam = BeatTime::ONE;
        let nearby = BeatTime::from_raw(seam.raw() + 1);
        let tempo = TempoMap::new(
            44_100,
            vec![
                TempoPoint::new(BeatTime::ZERO, Tempo::DEFAULT),
                TempoPoint::new(seam, Tempo::new(100_000_000).unwrap()),
                TempoPoint::new(nearby, Tempo::new(150_000_000).unwrap()),
            ],
        )
        .unwrap();
        let base = ResolvedInputGrid::new(vec![
            MusicalGridSegment::new(BeatTime::ZERO, None, BeatTime::from_ratio(1, 8).unwrap())
                .unwrap(),
        ])
        .unwrap();
        let frame = |beat| tempo.beat_to_frame(beat).unwrap();
        let marks = [
            BeatTime::ZERO,
            seam,
            nearby,
            BeatTime::from_ratio(3, 2).unwrap(),
            BeatTime::from_quarters(2).unwrap(),
        ];
        let rounded = marks.map(frame);
        assert_eq!(rounded[1], rounded[2]);
        let start = frame(BeatTime::from_ratio(1, 2).unwrap());
        let end = rounded[4];
        let visible = base
            .clone()
            .with_visible_landmarks(start, end, marks.to_vec())
            .unwrap();
        for boundary in [0, start, rounded[1], rounded[3], end] {
            for threshold in [boundary.saturating_sub(1), boundary, boundary + 1] {
                let plain = base.next_frame(&tempo, threshold).unwrap();
                let expected = if plain < start || threshold >= end {
                    plain
                } else {
                    rounded
                        .iter()
                        .copied()
                        .find(|f| (threshold.max(start)..end).contains(f))
                        .unwrap_or_else(|| base.next_frame(&tempo, end).unwrap())
                };
                assert_eq!(
                    visible.next_frame(&tempo, threshold).unwrap(),
                    expected,
                    "threshold={threshold}"
                );
            }
        }
    }

    #[test]
    fn invalid_partitions_and_overflow_are_explicit() {
        assert!(MusicalGridSegment::new(BeatTime::ZERO, None, BeatTime::ZERO).is_err());
        assert!(ResolvedInputGrid::new(vec![]).is_err());
        assert!(
            ResolvedInputGrid::new(vec![
                MusicalGridSegment::new(BeatTime::ONE, None, BeatTime::ONE).unwrap()
            ])
            .is_err()
        );
        let segment =
            MusicalGridSegment::new(BeatTime::ZERO, None, BeatTime::from_raw(u64::MAX)).unwrap();
        assert_eq!(
            segment.nearest(BeatTime::from_raw(u64::MAX)),
            Some(BeatTime::from_raw(u64::MAX))
        );
        assert!(
            ResolvedInputGrid::off()
                .with_visible_landmarks(0, 1, vec![BeatTime::ZERO])
                .is_err()
        );
    }
}
