use super::*;

mod host;
mod provider;

enum BeatSample<'a> {
    Point(&'a PreparedParameterAutomationPoint),
    Constant {
        normalized: f32,
        canonical: CanonicalValue,
    },
    Interpolated {
        lane: &'a PreparedParameterAutomationLane,
        normalized: f32,
    },
}

pub struct ParameterAutomationBlock<'a> {
    pub(crate) edit: EditCursor,
    pub(super) program: &'a PreparedParameterAutomation,
    pub(super) clock: Option<&'a dyn NativeInstrumentClock>,
    pub(super) frames: usize,
    pub(super) input: Option<(DeviceAutomationTarget, CanonicalValue)>,
    pub(super) second_input: Option<(DeviceAutomationTarget, CanonicalValue)>,
    pub(super) external: Option<&'a dyn ExternalParameterAutomation>,
}

/// Shared curved-segment interpolation used across scalar, cursor, and block paths.
pub(super) fn interpolate_curve_normalized(
    mapping: &Mapping,
    left: &PreparedParameterAutomationPoint,
    right: &PreparedParameterAutomationPoint,
    beat: u64,
) -> Option<f32> {
    let span = right.point.beat_raw.checked_sub(left.point.beat_raw)?;
    if span == 0 {
        return Some(left.point.normalized);
    }
    let elapsed = beat.checked_sub(left.point.beat_raw)?;
    if elapsed == 0 || left.point.normalized == right.point.normalized {
        return Some(left.point.normalized);
    }
    if elapsed >= span {
        return Some(right.point.normalized);
    }
    let fraction = elapsed as f64 / span as f64;
    let start = f64::from(left.position);
    let end = f64::from(right.position);
    let tension = left.point.curve_tension_millis;
    let t = if tension == 0 {
        fraction
    } else {
        curve_shape(fraction, tension)
    };
    let position = start + (end - start) * t;
    let scale = mapping.scale();
    if scale == AutomationScale::IDENTITY {
        return Some(position as f32);
    }
    Some(scale.normalized(position) as f32)
}

/// Advance a monotonic curve-point cursor forward, falling back to binary search
/// only if `beat` steps backwards (e.g., across a loop wrap).
pub(super) fn advance_point_cursor(
    points: &[PreparedParameterAutomationPoint],
    beat: u64,
    cursor: &mut usize,
    last_beat: &mut Option<u64>,
) -> usize {
    let next = if last_beat.is_some_and(|prev| beat >= prev) {
        while *cursor < points.len() && points[*cursor].point.beat_raw <= beat {
            *cursor += 1;
        }
        *cursor
    } else {
        *cursor = points.partition_point(|p| p.point.beat_raw <= beat);
        *cursor
    };
    *last_beat = Some(beat);
    next
}

impl ParameterAutomationBlock<'_> {
    pub(super) fn external_normalized(
        &self,
        target: DeviceAutomationTarget,
        offset: usize,
    ) -> Option<f32> {
        let external = self.external?;
        external.targets().binary_search(&target).ok()?;
        Some(external.value_at(target, offset)?.get())
    }

    pub(super) fn external_value(
        &self,
        index: usize,
        target: DeviceAutomationTarget,
        offset: usize,
    ) -> Option<CanonicalValue> {
        let normalized = self.external_normalized(target, offset)?;
        self.program
            .lanes
            .get(index)?
            .mapping
            .value(normalized)
            .ok()
    }

    fn evaluate_at_beat(&self, index: usize, beat: u64) -> Option<BeatSample<'_>> {
        let lane = self.program.lanes.get(index)?;
        if !lane.touch.is_empty() {
            let spans = self.program.touch.get(lane.touch.clone())?;
            let next = spans.partition_point(|span| span.start_beat <= beat);
            if let Some(span) = next.checked_sub(1).and_then(|i| spans.get(i))
                && beat < span.end_beat
            {
                let steps = self.program.points.get(span.points.clone())?;
                let point = steps.partition_point(|point| point.point.beat_raw <= beat);
                return steps.get(point.checked_sub(1)?).map(BeatSample::Point);
            }
        }
        let PreparedLaneSource::Curve { points, constant } = &lane.source else {
            return None;
        };
        let points = self.program.points.get(points.clone())?;
        if let Some(value) = constant {
            return Some(BeatSample::Constant {
                normalized: points.first()?.point.normalized,
                canonical: *value,
            });
        }
        let next = points.partition_point(|point| point.point.beat_raw <= beat);
        if next == 0 {
            return points.first().map(BeatSample::Point);
        }
        let left = points.get(next - 1)?;
        match points.get(next) {
            Some(right)
                if !left.point.step && !lane.mapping.discrete() && beat != left.point.beat_raw =>
            {
                let normalized = interpolate_curve_normalized(&lane.mapping, left, right, beat)?;
                Some(BeatSample::Interpolated { lane, normalized })
            }
            _ => Some(BeatSample::Point(left)),
        }
    }

    pub(super) fn normalized_at_beat(&self, index: usize, beat: u64) -> Option<f32> {
        match self.evaluate_at_beat(index, beat)? {
            BeatSample::Point(point) => Some(point.point.normalized),
            BeatSample::Constant { normalized, .. } => Some(normalized),
            BeatSample::Interpolated { normalized, .. } => Some(normalized),
        }
    }

    pub(super) fn value_at_beat(&self, index: usize, beat: u64) -> Option<CanonicalValue> {
        match self.evaluate_at_beat(index, beat)? {
            BeatSample::Point(point) => Some(point.canonical),
            BeatSample::Constant { canonical, .. } => Some(canonical),
            BeatSample::Interpolated { lane, normalized } => lane.mapping.value(normalized).ok(),
        }
    }

    /// Returns `Some(constant_canonical)` when lane `index` evaluates to an identical
    /// `Option<CanonicalValue>` across every beat in `min_beat..=max_beat`.
    pub(super) fn constant_canonical_in_range(
        &self,
        index: usize,
        min_beat: u64,
        max_beat: u64,
    ) -> Option<Option<CanonicalValue>> {
        let lane = self.program.lanes.get(index)?;
        if !lane.touch.is_empty() {
            let spans = self.program.touch.get(lane.touch.clone())?;
            if min_beat == max_beat {
                return Some(self.value_at_beat(index, min_beat));
            }
            let pos = spans.partition_point(|span| span.end_beat <= min_beat);
            if spans
                .get(pos)
                .is_some_and(|span| span.start_beat <= max_beat)
            {
                return None;
            }
        }
        match &lane.source {
            PreparedLaneSource::BaseFallback => Some(None),
            PreparedLaneSource::Curve {
                constant: Some(value),
                ..
            } => Some(Some(*value)),
            PreparedLaneSource::Curve {
                points,
                constant: None,
            } => {
                if min_beat == max_beat {
                    return Some(self.value_at_beat(index, min_beat));
                }
                let points = self.program.points.get(points.clone())?;
                let next_min = points.partition_point(|p| p.point.beat_raw <= min_beat);
                let next_max = points.partition_point(|p| p.point.beat_raw <= max_beat);
                if next_min != next_max {
                    return None;
                }
                if next_min == 0 {
                    Some(points.first().map(|p| p.canonical))
                } else {
                    let left = &points[next_min - 1];
                    match points.get(next_min) {
                        Some(right)
                            if !left.point.step
                                && !lane.mapping.discrete()
                                && left.point.normalized != right.point.normalized =>
                        {
                            None
                        }
                        _ => Some(Some(left.canonical)),
                    }
                }
            }
        }
    }
}
