//! Fit the project's editable rational arcs to continuous control samples.
//! Work only on control-side data. Never smooth discrete changes or splice guards.
use hex_project::{
    AutomationInterpolation, AutomationPoint, BeatTime, CurveTension, MixerAutomationPoint,
};

type Sample = (BeatTime, f32);

/// Half a percentage point on normalized controls. Prefer a straight line
/// whenever it already meets the same error bound.
const ERROR: f64 = 0.005;

pub(crate) fn fit(
    samples: &[Sample],
    budget: usize,
) -> Option<Vec<(Sample, AutomationInterpolation)>> {
    let last = samples.len().checked_sub(1)?;
    let mut result = Vec::new();
    let mut stack = vec![(0, last, 0)];
    while let Some((start, end, depth)) = stack.pop() {
        if start == end {
            continue;
        }
        let segment = &samples[start..=end];
        let (shape, split) = fit_segment(segment);
        if let Some(offset) = split {
            // Pathological sawtooth input can repeatedly split at an edge.
            // Bound rescans by bisecting remaining spans after 16 levels.
            let mid = if depth < 16 {
                start + offset
            } else {
                start + (end - start) / 2
            };
            stack.push((mid, end, depth + 1));
            stack.push((start, mid, depth + 1));
        } else {
            result.push((samples[start], shape));
        }
        if result.len() + stack.len() >= budget {
            return None;
        }
    }
    result.push((samples[last], AutomationInterpolation::Linear));
    Some(result)
}

fn fit_segment(samples: &[Sample]) -> (AutomationInterpolation, Option<usize>) {
    let (begin, a) = samples[0];
    let (end, b) = samples[samples.len() - 1];
    let width = end.raw().saturating_sub(begin.raw()).max(1) as f64;
    let a = f64::from(a);
    let b = f64::from(b);
    let interior = samples[1..samples.len() - 1].iter().map(|&(beat, value)| {
        (
            beat.raw().saturating_sub(begin.raw()) as f64 / width,
            f64::from(value),
        )
    });
    let (shape, split, error) = fit_arc(a, b, interior);
    (shape, (error > ERROR).then_some(split))
}

fn fit_arc(
    a: f64,
    b: f64,
    interior: impl Iterator<Item = (f64, f64)> + Clone,
) -> (AutomationInterpolation, usize, f64) {
    let worst = |shape: AutomationInterpolation| {
        interior
            .clone()
            .enumerate()
            .map(|(i, (t, v))| (i + 1, (shape.interpolate(a, b, t) - v).abs()))
            .max_by(|x, y| x.1.total_cmp(&y.1))
    };
    let linear = AutomationInterpolation::Linear;
    let (split, error) = worst(linear).unwrap_or_default();
    if error <= ERROR {
        return (linear, split, error);
    }
    // Multiply the rational interpolation by its denominator. Each sample
    // then gives a linear equation for bow c: y - t*d = -c*(y*(1-2t) + t*d).
    let mut numerator = 0.0;
    let mut denominator = 0.0;
    for (t, v) in interior.clone() {
        let y = v - a;
        let ramp = t * (b - a);
        let weight = y * (1.0 - 2.0 * t) + ramp;
        numerator += weight * (ramp - y);
        denominator += weight * weight;
    }
    if a != b && denominator > 0.0 {
        let tension = (numerator / denominator / CurveTension::MAX_BOW).clamp(-1.0, 1.0);
        if let Ok(bow) = CurveTension::from_f32(tension as f32)
            && bow != CurveTension::LINEAR
            && let Some((index, residual)) = worst(AutomationInterpolation::Curve(bow))
            && residual < error
        {
            return (AutomationInterpolation::Curve(bow), index, residual);
        }
    }
    (linear, split, error)
}

pub(crate) fn split_shape(
    left: MixerAutomationPoint,
    right: MixerAutomationPoint,
    beat: hex_project::BeatTime,
) -> Result<(AutomationInterpolation, AutomationInterpolation), &'static str> {
    use AutomationInterpolation::Curve;
    let Curve(tension) = left.outgoing else {
        return Ok((left.outgoing, left.outgoing));
    };
    // Restrict CurveTension::shape's rational function to [0,t] and [t,1],
    // normalizing both axes. MAX_BOW < 1 keeps both denominators positive.
    if beat < left.beat || beat > right.beat || right.beat <= left.beat {
        return Err("invalid automation curve split");
    }
    let t = (beat.raw() - left.beat.raw()) as f64 / (right.beat.raw() - left.beat.raw()) as f64;
    let u = tension.as_f64();
    let c = u * CurveTension::MAX_BOW;
    let curve = |value: f64| {
        CurveTension::from_f32(value as f32)
            .map(Curve)
            .map_err(|error| error.0)
    };
    Ok((
        curve(u * t / (1.0 + c * (1.0 - t)))?,
        curve(u * (1.0 - t) / (1.0 - c * t))?,
    ))
}

fn removable(points: &[AutomationPoint]) -> impl Iterator<Item = usize> + '_ {
    points.windows(3).enumerate().filter_map(|(i, triple)| {
        let [a, b, c] = triple else { return None };
        (a.beat < b.beat
            && b.beat < c.beat
            && a.outgoing != AutomationInterpolation::Step
            && b.outgoing != AutomationInterpolation::Step)
            .then_some(i + 1)
    })
}

/// Whether this continuous lane selection has an interior node that can
/// be removed without crossing a step or a same-beat discontinuity.
pub fn can_simplify(points: &[AutomationPoint]) -> bool {
    points.len() <= hex_project::MAX_DEVICE_AUTOMATION_POINTS_PER_LANE
        && removable(points).next().is_some()
}

/// Reduce one contiguous slice of a continuous device envelope. Keep both
/// endpoint values and the last outgoing shape so neither adjacent span changes.
/// Rank independent merges by maximum sampled deviation from the existing arcs.
/// Repeating the operation refits the new curve, with no hidden tolerance state.
pub fn simplify(points: &[AutomationPoint]) -> Option<Vec<AutomationPoint>> {
    if points.len() > hex_project::MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
        return None;
    }
    let mut candidates = Vec::new();
    for i in removable(points) {
        let (left, mid, right) = (points[i - 1], points[i], points[i + 1]);
        let t =
            (mid.beat.raw() - left.beat.raw()) as f64 / (right.beat.raw() - left.beat.raw()) as f64;
        let a = f64::from(left.value.get());
        let b = f64::from(mid.value.get());
        let c = f64::from(right.value.get());
        // Score the interiors too: matching the middle node alone can
        // flatten a pair of strongly bowed segments.
        let samples = [0.25, 0.5, 0.75]
            .into_iter()
            .map(|u| (u * t, left.outgoing.interpolate(a, b, u)))
            .chain(std::iter::once((t, b)))
            .chain(
                [0.25, 0.5, 0.75]
                    .into_iter()
                    .map(|u| (t + u * (1.0 - t), mid.outgoing.interpolate(b, c, u))),
            );
        let (shape, _, error) = fit_arc(a, c, samples);
        candidates.push((error, i, shape));
    }
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|x, y| x.0.total_cmp(&y.0));
    // Adjacent removals would invalidate each other's fitted endpoints.
    let mut remaining = candidates.len().div_ceil(3);
    let mut result = points.to_vec();
    let mut removed = vec![false; points.len()];
    for (_, i, shape) in candidates {
        if removed[i - 1] || removed[i + 1] {
            continue;
        }
        result[i - 1].outgoing = shape;
        removed[i] = true;
        remaining -= 1;
        if remaining == 0 {
            break;
        }
    }
    Some(
        result
            .into_iter()
            .zip(removed)
            .filter_map(|(point, removed)| (!removed).then_some(point))
            .collect(),
    )
}
