//! Preserve exterior automation while splicing captured curves and touch spans.
use super::{CAPTURE_TIME_ERROR, samples::thin_samples};
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime, DeviceAutomationTouchSpan,
    DeviceAutomationTouchStep, GainInterpolation, GainPoint, MAX_DEVICE_AUTOMATION_POINTS_PER_LANE,
    MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE, MAX_GAIN_POINTS_PER_TRACK,
    MAX_MIXER_AUTOMATION_POINTS_PER_LANE, MixerAutomationPoint,
};

pub(super) fn eval_gain_envelope(points: &[GainPoint], beat: BeatTime) -> Option<f32> {
    let first = points.first()?;
    let next = points.partition_point(|point| point.beat <= beat);
    if next == 0 {
        return Some(first.gain);
    }
    let left = &points[next - 1];
    if beat == left.beat {
        return Some(left.gain);
    }
    let Some(right) = points.get(next) else {
        return Some(left.gain);
    };
    if left.outgoing == GainInterpolation::Step {
        return Some(left.gain);
    }
    let span = right.beat.raw().checked_sub(left.beat.raw())?;
    if span == 0 {
        return Some(left.gain);
    }
    let elapsed = beat.raw().checked_sub(left.beat.raw())?;
    let t = elapsed as f64 / span as f64;
    let end_gain = right.incoming_gain.unwrap_or(right.gain);
    Some((f64::from(left.gain) + (f64::from(end_gain) - f64::from(left.gain)) * t) as f32)
}

// Mixer values use their native range. Device values must remain normalized.
// Both point types have identical interpolation and splice semantics.
pub(super) trait CapturePoint: Copy {
    const LIMIT: usize;
    const LIMIT_ERROR: &'static str;
    fn raw_point(self) -> MixerAutomationPoint;
    fn from_point(point: MixerAutomationPoint) -> Result<Self, &'static str>;
}

impl CapturePoint for MixerAutomationPoint {
    const LIMIT: usize = MAX_MIXER_AUTOMATION_POINTS_PER_LANE;
    const LIMIT_ERROR: &'static str = "mixer automation lane point limit reached";
    fn raw_point(self) -> MixerAutomationPoint {
        self
    }
    fn from_point(point: MixerAutomationPoint) -> Result<Self, &'static str> {
        Ok(point)
    }
}

impl CapturePoint for AutomationPoint {
    const LIMIT: usize = MAX_DEVICE_AUTOMATION_POINTS_PER_LANE;
    const LIMIT_ERROR: &'static str = "device automation lane point limit reached";
    fn raw_point(self) -> MixerAutomationPoint {
        MixerAutomationPoint {
            beat: self.beat,
            value: self.value.get(),
            outgoing: self.outgoing,
        }
    }
    fn from_point(point: MixerAutomationPoint) -> Result<Self, &'static str> {
        Ok(Self {
            beat: point.beat,
            value: AutomationValue::new(point.value.clamp(0.0, 1.0)).map_err(|error| error.0)?,
            outgoing: point.outgoing,
        })
    }
}

pub(super) fn eval_envelope<P: CapturePoint>(points: &[P], beat: BeatTime) -> Option<f32> {
    let next = points.partition_point(|p| p.raw_point().beat <= beat);
    if next == 0 {
        return Some(points.first()?.raw_point().value);
    }
    let left = points[next - 1].raw_point();
    let Some(right) = points.get(next) else {
        return Some(left.value);
    };
    if beat == left.beat || left.outgoing == AutomationInterpolation::Step {
        return Some(left.value);
    }
    let right = right.raw_point();
    let t = (beat.raw() - left.beat.raw()) as f64 / (right.beat.raw() - left.beat.raw()) as f64;
    Some(
        left.outgoing
            .interpolate(f64::from(left.value), f64::from(right.value), t) as f32,
    )
}

// Several beat ticks can quantize to one audio frame. Keep splice
// boundaries distinct from the endpoints and reuse adjacent authored points.
fn boundary_frames(
    tempo: &hex_project::TempoMap,
    endpoint: BeatTime,
    neighbor: Option<BeatTime>,
) -> Result<(u64, Option<u64>), &'static str> {
    let frame = tempo
        .beat_to_frame(endpoint)
        .map_err(|_| CAPTURE_TIME_ERROR)?;
    let neighbor = neighbor
        .map(|beat| tempo.beat_to_frame(beat))
        .transpose()
        .map_err(|_| CAPTURE_TIME_ERROR)?;
    if neighbor == Some(frame) {
        return Err("capture boundary shares an audio frame with existing automation");
    }
    Ok((frame, neighbor))
}

fn guard_beat(
    tempo: &hex_project::TempoMap,
    endpoint: BeatTime,
    neighbor: Option<BeatTime>,
    before: bool,
) -> Result<Option<BeatTime>, &'static str> {
    let (frame, neighbor) = boundary_frames(tempo, endpoint, neighbor)?;
    let adjacent = if before {
        frame.checked_sub(1)
    } else if endpoint.raw() == u64::MAX {
        None
    } else {
        frame.checked_add(1)
    };
    adjacent
        .filter(|&frame| Some(frame) != neighbor)
        .map(|frame| tempo.frame_to_beat(frame))
        .transpose()
        .map_err(|_| CAPTURE_TIME_ERROR)
}

pub(super) fn build_spliced_gain_envelope(
    tempo: &hex_project::TempoMap,
    existing: &[GainPoint],
    samples: &[(BeatTime, f32)],
    discrete: bool,
) -> Result<Vec<GainPoint>, &'static str> {
    let span_start = samples[0].0;
    let span_end = samples[samples.len() - 1].0;
    let prefix = &existing[..existing.partition_point(|p| p.beat < span_start)];
    let (before, suffix) = existing.split_at(existing.partition_point(|p| p.beat <= span_end));

    // The engine keeps the final knot on each audio frame. A new start
    // could otherwise replace the previous knot's distinct incoming value.
    if let Some(previous) = prefix.last()
        && existing
            .get(prefix.len())
            .is_none_or(|p| p.beat != span_start)
    {
        boundary_frames(tempo, span_start, Some(previous.beat))?;
    }

    // Playback holds the first point's gain before its frame. Its incoming
    // value only affects a preceding linear segment.
    let left_guard = existing
        .first()
        .filter(|p| prefix.is_empty() && span_start != BeatTime::ZERO && p.gain != samples[0].1)
        .map(|p| GainPoint {
            beat: BeatTime::ZERO,
            gain: p.gain,
            incoming_gain: None,
            outgoing: GainInterpolation::Step,
        });

    let matching_end = before
        .last()
        .filter(|p| p.beat == span_end && p.gain == samples[samples.len() - 1].1);
    let right_guard = if existing.is_empty() || matching_end.is_some() {
        None
    } else if before.last().is_some_and(|p| {
        p.outgoing == GainInterpolation::Step && p.gain == samples[samples.len() - 1].1
    }) {
        boundary_frames(tempo, span_end, suffix.first().map(|p| p.beat))?;
        None
    } else {
        guard_beat(tempo, span_end, suffix.first().map(|p| p.beat), false)?.and_then(|beat| {
            Some(GainPoint {
                beat,
                gain: eval_gain_envelope(existing, beat)?,
                incoming_gain: None,
                outgoing: before
                    .last()
                    .map_or(GainInterpolation::Step, |p| p.outgoing),
            })
        })
    };
    let reserved = prefix.len()
        + suffix.len()
        + usize::from(left_guard.is_some())
        + usize::from(right_guard.is_some());
    if reserved + samples.len().min(2) > MAX_GAIN_POINTS_PER_TRACK {
        return Err("track gain automation point limit reached");
    }
    let budget = MAX_GAIN_POINTS_PER_TRACK - reserved;
    let thinned = thin_samples(samples, discrete, budget)?;

    let incoming_at_start = existing
        .get(prefix.len())
        .filter(|p| p.beat == span_start)
        .and_then(|p| p.incoming_gain)
        .or_else(|| eval_gain_envelope(existing, span_start))
        .filter(|&prev| prev != thinned[0].1);

    let interp = if discrete {
        GainInterpolation::Step
    } else {
        GainInterpolation::Linear
    };

    let mut out = Vec::with_capacity(reserved + thinned.len());
    out.extend(left_guard);
    out.extend_from_slice(prefix);
    for (idx, &(beat, gain)) in thinned.iter().enumerate() {
        out.push(GainPoint {
            incoming_gain: if idx == 0 { incoming_at_start } else { None },
            beat,
            gain: gain.clamp(0.0, 2.0),
            outgoing: if beat == span_end && !existing.is_empty() {
                matching_end.map_or(GainInterpolation::Step, |p| p.outgoing)
            } else {
                interp
            },
        });
    }
    out.extend(right_guard);
    out.extend_from_slice(suffix);
    Ok(out)
}

pub(super) fn build_spliced_envelope<P: CapturePoint>(
    tempo: &hex_project::TempoMap,
    existing: &[P],
    samples: &[(BeatTime, f32)],
    discrete: bool,
) -> Result<Vec<P>, &'static str> {
    let end = samples.last().ok_or("empty automation capture")?.0;
    splice_through(tempo, existing, samples, discrete, end)
}

fn capture_interpolation(discrete: bool) -> AutomationInterpolation {
    if discrete {
        AutomationInterpolation::Step
    } else {
        AutomationInterpolation::Linear
    }
}

fn splice_through<P: CapturePoint>(
    tempo: &hex_project::TempoMap,
    existing: &[P],
    samples: &[(BeatTime, f32)],
    discrete: bool,
    span_end: BeatTime,
) -> Result<Vec<P>, &'static str> {
    // Adjacent audio frames already isolate the punch. Continuous guards
    // must remain editable ramps rather than introducing authored holds.
    let interp = capture_interpolation(discrete);
    let span_start = samples.first().ok_or("empty automation capture")?.0;
    // Reserve the hold separately. Thinning must retain the actual last
    // movement even when a long take exhausts the lane's point budget.
    let &(last, value) = samples.last().ok_or("empty automation capture")?;
    let hold = (last < span_end).then_some((span_end, value));
    let prefix = &existing[..existing.partition_point(|p| p.raw_point().beat < span_start)];
    let (before, suffix) =
        existing.split_at(existing.partition_point(|p| p.raw_point().beat <= span_end));

    let guard = |beat, outgoing| {
        let value = eval_envelope(existing, beat)?;
        Some(MixerAutomationPoint {
            beat,
            value,
            outgoing,
        })
    };
    let matches_start = existing.get(prefix.len()).is_some_and(|p| {
        let p = p.raw_point();
        p.beat == span_start && p.value == samples[0].1
    });
    let left_guard = if existing.is_empty() || matches_start {
        None
    } else if let Some(left) = prefix.last().map(|p| p.raw_point())
        && left.outgoing == AutomationInterpolation::Step
    {
        // This segment already holds the incoming value until the start.
        boundary_frames(tempo, span_start, Some(left.beat))?;
        None
    } else {
        guard_beat(
            tempo,
            span_start,
            prefix.last().map(|p| p.raw_point().beat),
            true,
        )?
        .and_then(|beat| guard(beat, interp))
    };
    let previous = before.last().map(|p| p.raw_point());
    let outgoing = previous.map_or(interp, |p| p.outgoing);
    // Restarting a curved segment even one frame later changes its shape.
    // A matching breakpoint can carry the original segment directly.
    let matches_end =
        previous.is_some_and(|p| p.beat == span_end && p.value == samples[samples.len() - 1].1);
    let mut right_guard = if existing.is_empty() || matches_end {
        None
    } else if outgoing == AutomationInterpolation::Step
        && previous.is_some_and(|p| p.value == samples[samples.len() - 1].1)
    {
        // The new endpoint continues the same hold until the next knot.
        boundary_frames(tempo, span_end, suffix.first().map(|p| p.raw_point().beat))?;
        None
    } else {
        guard_beat(
            tempo,
            span_end,
            suffix.first().map(|p| p.raw_point().beat),
            false,
        )?
        .and_then(|beat| guard(beat, outgoing))
    };
    // A punch inside an arc must restrict its tension to each surviving
    // subsegment, just as a mixer take does. Retain matching knots exactly.
    if let (Some(guard), Some(left), Some(right)) = (&mut right_guard, previous, suffix.first()) {
        guard.outgoing = super::curves::split_shape(left, right.raw_point(), guard.beat)?.1;
    }
    let reserved = usize::from(hold.is_some())
        + prefix.len()
        + suffix.len()
        + usize::from(left_guard.is_some())
        + usize::from(right_guard.is_some());
    if reserved + samples.len().min(2) > P::LIMIT {
        return Err(P::LIMIT_ERROR);
    }
    let budget = P::LIMIT - reserved;
    let thinned = if !discrete && let Some(points) = super::curves::fit(samples, budget) {
        points
    } else {
        // Preserve the established extrema fallback for over-budget motion.
        thin_samples(samples, discrete, budget)?
            .into_iter()
            .map(|sample| (sample, interp))
            .collect()
    };

    let mut out = Vec::with_capacity(reserved + thinned.len());
    out.extend_from_slice(prefix);
    if let Some(guard) = left_guard {
        if let (Some(last), Some(right)) = (out.last_mut(), existing.get(prefix.len())) {
            let mut left = last.raw_point();
            left.outgoing = super::curves::split_shape(left, right.raw_point(), guard.beat)?.0;
            *last = P::from_point(left)?;
        }
        out.push(P::from_point(guard)?);
    }
    for ((beat, value), shape) in thinned
        .into_iter()
        .chain(hold.map(|sample| (sample, interp)))
    {
        out.push(P::from_point(MixerAutomationPoint {
            beat,
            value,
            outgoing: if beat == span_end && matches_end {
                outgoing
            } else if beat == span_end && !existing.is_empty() {
                interp
            } else {
                shape
            },
        })?);
    }
    if let Some(guard) = right_guard {
        out.push(P::from_point(guard)?);
    }
    out.extend_from_slice(suffix);
    Ok(out)
}

pub(super) fn build_device_touch_span(
    tempo: &hex_project::TempoMap,
    samples: &[(BeatTime, f32)],
) -> Result<DeviceAutomationTouchSpan, &'static str> {
    let start = samples[0].0;
    // The exclusive end must remain later even after conversion to frames.
    let end =
        guard_beat(tempo, samples[samples.len() - 1].0, None, false)?.ok_or(CAPTURE_TIME_ERROR)?;
    let mut steps: Vec<DeviceAutomationTouchStep> = Vec::new();
    let mut previous = None;
    for &(beat, raw_value) in samples {
        let value = AutomationValue::new(raw_value.clamp(0.0, 1.0)).map_err(|error| error.0)?;
        if steps.last().is_some_and(|s| s.value == value) {
            continue;
        }
        if steps.len() == MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE {
            return Err("automation transitions exceed the touch step limit");
        }
        let frame = tempo.beat_to_frame(beat).map_err(|_| CAPTURE_TIME_ERROR)?;
        if previous.is_some_and(|prev| frame <= prev) {
            return Err("captured touch changes must advance by at least one audio frame");
        }
        previous = Some(frame);
        steps.push(DeviceAutomationTouchStep { beat, value });
    }
    Ok(DeviceAutomationTouchSpan { start, end, steps })
}

/// Projected spans are half-open. Keep the final delivered value through the
/// last covered frame so the ordinary capture splice restores at release.
pub(crate) fn recorded_curve(
    tempo: &hex_project::TempoMap,
    existing: &[AutomationPoint],
    base: AutomationValue,
    spans: &[DeviceAutomationTouchSpan],
) -> Result<Vec<AutomationPoint>, &'static str> {
    recorded_points(tempo, existing, base, spans, false)
}

pub(crate) fn recorded_points(
    tempo: &hex_project::TempoMap,
    existing: &[AutomationPoint],
    base: AutomationValue,
    spans: &[DeviceAutomationTouchSpan],
    discrete: bool,
) -> Result<Vec<AutomationPoint>, &'static str> {
    let mut points = existing.to_vec();
    if points.is_empty() {
        points.push(AutomationPoint {
            beat: BeatTime::ZERO,
            value: base,
            outgoing: capture_interpolation(discrete),
        });
    }
    for span in spans {
        let samples: Vec<_> = span
            .steps
            .iter()
            .map(|step| (step.beat, step.value.get()))
            .collect();
        let frame = tempo
            .beat_to_frame(span.end)
            .map_err(|_| CAPTURE_TIME_ERROR)?
            .checked_sub(1)
            .ok_or(CAPTURE_TIME_ERROR)?;
        let end = tempo.frame_to_beat(frame).map_err(|_| CAPTURE_TIME_ERROR)?;
        points = splice_through(tempo, &points, &samples, discrete, end)?;
    }
    Ok(points)
}
