//! Fit the project's editable rational arcs to continuous control samples.
//! Work only on control-side data. Never smooth discrete changes or splice guards.
use hex_project::{AutomationInterpolation, BeatTime, CurveTension, MixerAutomationPoint};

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
    let interior = || {
        samples[1..samples.len() - 1].iter().map(|&(beat, value)| {
            (
                beat.raw().saturating_sub(begin.raw()) as f64 / width,
                f64::from(value),
            )
        })
    };
    let worst = |shape: AutomationInterpolation| {
        interior()
            .enumerate()
            .map(|(i, (t, v))| (i + 1, (shape.interpolate(a, b, t) - v).abs()))
            .max_by(|x, y| x.1.total_cmp(&y.1))
    };
    let linear = AutomationInterpolation::Linear;
    let Some((split, error)) = worst(linear).filter(|(_, e)| *e > ERROR) else {
        return (linear, None);
    };
    // Multiply the rational interpolation by its denominator. Each sample
    // then gives a linear equation for bow c: y - t*d = -c*(y*(1-2t) + t*d).
    let mut numerator = 0.0;
    let mut denominator = 0.0;
    for (t, v) in interior() {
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
            return (
                AutomationInterpolation::Curve(bow),
                (residual > ERROR).then_some(index),
            );
        }
    }
    (linear, Some(split))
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
