//! Fit the project's editable rational arcs to continuous control samples.
//! Work only on control-side data. Never smooth discrete changes or splice guards.
use hex_project::{
    AutomationInterpolation, AutomationPoint, BeatTime, CurveTension, MixerAutomationPoint,
};

type Sample = (BeatTime, f32);

/// Maximum deviation from a captured value before splitting the arc.
const ERROR: f64 = 0.005;
/// Keep a straight line when it already fits within 0.05% of full scale.
const LINEAR_ERROR: f64 = 0.0005;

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
                start + hold_boundary(segment).unwrap_or(offset)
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

/// A long flat tail can pull the best single arc away from the ramp.
/// Split at the hold. A quantized control reaches its last displayed value
/// about half a step early, so also try that offset when it lets the whole
/// ramp fit within tolerance, including the first samples of the plateau.
fn hold_boundary(samples: &[Sample]) -> Option<usize> {
    let last = samples.last()?.1;
    let previous = samples.iter().rposition(|sample| sample.1 != last)?;
    let edge = previous + 1;
    let held = samples.len() - edge;
    if held < 3 {
        return None;
    }
    let step = samples[..edge]
        .iter()
        .rev()
        .take_while(|sample| sample.1 == samples[previous].1)
        .count();
    if held < 2 * step {
        return None;
    }
    let adjusted = edge + step / 2;
    if step > 1
        && fit_segment(&samples[..=edge]).1.is_some()
        && fit_segment(&samples[..=adjusted]).1.is_none()
    {
        return Some(adjusted);
    }
    Some(edge)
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
    // Every interior value falls monotonically with tension on a rising
    // segment (and rises on a falling one). Balance the largest errors on
    // either side directly on the project's integer tension grid. This finds
    // the smallest peak error in at most 11 scans, without rounding a fit
    // out of tolerance or splitting a smooth sweep at an isolated noisy sample.
    let mut low = CurveTension::MIN_MILLIS;
    let mut high = CurveTension::MAX_MILLIS;
    let mut best = (AutomationInterpolation::Linear, 0, f64::INFINITY);
    while low <= high {
        let mid = low + (high - low) / 2;
        let shape = if mid == 0 {
            AutomationInterpolation::Linear
        } else if let Ok(tension) = CurveTension::from_millis(mid) {
            AutomationInterpolation::Curve(tension)
        } else {
            break;
        };
        let mut above = 0.0_f64;
        let mut below = 0.0_f64;
        let mut split = 0;
        for (i, (t, value)) in interior.clone().enumerate() {
            let error = shape.interpolate(a, b, t) - value;
            if error.abs() > above.max(below) {
                split = i + 1;
            }
            above = above.max(error);
            below = below.max(-error);
        }
        let peak = above.max(below);
        if peak < best.2 {
            best = (shape, split, peak);
        }
        if a == b || above == below || (mid == 0 && peak <= LINEAR_ERROR) {
            break;
        }
        if (above > below) == (b > a) {
            low = mid + 1;
        } else {
            high = mid - 1;
        }
    }
    best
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
    // Refit a second time on dense ranges so adjacent low-error merges can
    // be considered together. Leave a small selection editable one node at a time.
    let first = simplify_pass(points)?;
    if first.len() > 4
        && let Some(second) = simplify_pass(&first)
    {
        return Some(second);
    }
    Some(first)
}

fn simplify_pass(points: &[AutomationPoint]) -> Option<Vec<AutomationPoint>> {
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
