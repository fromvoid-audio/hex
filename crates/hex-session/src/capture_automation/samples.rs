//! Map transport to beats, resolve loop passes, and thin to the lane budget.
use super::{CAPTURE_TIME_ERROR, CaptureAutomationEvent};
use hex_project::{BeatTime, Project};
use std::collections::BTreeMap;
/// Default collinear thinning tolerance for continuous automation curves.
const DEFAULT_THIN_EPSILON: f32 = 0.0005;

/// Convert chronological lane events into a strictly beat-ordered `(BeatTime, f32)`
/// curve, splitting on loop wraps so later passes cleanly overwrite earlier passes
/// over overlapping beat spans.
pub(super) fn map_lane_events_to_samples(
    project: &Project,
    playing: bool,
    phrase_start_ns: u64,
    cursor_frame: u64,
    events: &[CaptureAutomationEvent],
) -> Result<Vec<(BeatTime, f32)>, &'static str> {
    let mut samples: Vec<(BeatTime, f32)> = Vec::with_capacity(events.len());

    for &event in events {
        let frame = if playing {
            event.transport.arrangement_frame
        } else {
            let ns = event.timestamp_ns.saturating_sub(phrase_start_ns);
            let elapsed = crate::capture_history::elapsed_frames(ns, project.sample_rate());
            let elapsed = u64::try_from(elapsed).map_err(|_| CAPTURE_TIME_ERROR)?;
            cursor_frame
                .checked_add(elapsed)
                .ok_or(CAPTURE_TIME_ERROR)?
        };
        let beat = project
            .tempo_map()
            .frame_to_beat(frame)
            .map_err(|_| CAPTURE_TIME_ERROR)?;

        if let Some(last) = samples.last_mut()
            && last.0 == beat
        {
            last.1 = event.value;
        } else {
            samples.push((beat, event.value));
        }
    }
    Ok(merge_passes(samples))
}

pub(super) fn merge_passes(mut samples: Vec<(BeatTime, f32)>) -> Vec<(BeatTime, f32)> {
    let mut passes = samples.chunk_by(|a, b| a.0 < b.0);
    let Some(first) = passes.next() else {
        return samples;
    };
    if first.len() == samples.len() {
        return samples;
    }
    if first.len() == 1 && samples.is_sorted_by(|a, b| a.0 > b.0) {
        samples.reverse();
        return samples;
    }
    // A single loop wrap is two increasing runs. Remove the covered
    // portion of the first run and move the second ahead of its tail.
    let Some(second) = passes.next() else {
        return samples;
    };
    if first.len() + second.len() == samples.len() {
        let from = first.partition_point(|p| p.0 < second[0].0);
        let through = first.partition_point(|p| p.0 <= second[second.len() - 1].0);
        let incoming = second.len();
        samples.drain(from..through);
        samples[from..].rotate_right(incoming);
        return samples;
    }
    // Only erase the ticks covered by a later pass. Each inserted tick
    // can be erased at most once, bounding total work to O(n log n).
    let mut merged: BTreeMap<_, _> = first.iter().copied().collect();
    for pass in std::iter::once(second).chain(passes) {
        if let &[(beat, value)] = pass {
            merged.insert(beat, value);
            continue;
        }
        let start = pass[0].0;
        let end = pass[pass.len() - 1].0;
        while let Some((&beat, _)) = merged.range(start..=end).next() {
            merged.remove(&beat);
        }
        merged.extend(pass.iter().copied());
    }
    samples.clear();
    samples.extend(merged);
    samples
}

/// Held values cannot be approximated by a line between their neighbors.
/// Preserve every transition or refuse the phrase before it can be consumed.
pub(super) fn thin_samples(
    samples: &[(BeatTime, f32)],
    discrete: bool,
    max_points: usize,
) -> Result<Vec<(BeatTime, f32)>, &'static str> {
    if samples.len().min(2) > max_points {
        return Err("automation endpoints exceed the lane point limit");
    }
    if !discrete {
        if samples.len() <= 2 {
            return Ok(samples.to_vec());
        }
        if let Some(reduced) = rdp_thin(samples, max_points) {
            return Ok(reduced);
        }
        // RDP could not represent this motion with a line. Consuming the
        // phrase here would silently discard all interior peaks and troughs.
        if max_points == 2 {
            return Err("free more automation points to preserve the captured motion");
        }
        return Ok(thin_by_range(samples, max_points));
    }
    let mut steps = Vec::with_capacity(samples.len().min(max_points));
    for (i, &(beat, value)) in samples.iter().enumerate() {
        if i + 1 != samples.len() && steps.last().is_some_and(|&(_, prev)| prev == value) {
            continue;
        }
        if steps.len() == max_points {
            return Err("automation transitions exceed the lane point limit");
        }
        steps.push((beat, value));
    }
    Ok(steps)
}

fn thin_by_range(samples: &[(BeatTime, f32)], max_points: usize) -> Vec<(BeatTime, f32)> {
    debug_assert!(max_points >= 3 && samples.len() >= 3);
    if samples.len() <= max_points {
        return samples.to_vec();
    }
    // Repeated values inside a flat span carry no extra information.
    // Keep its two edges so idle samples cannot crowd out nearby motion.
    let compacted;
    let runs = || samples.chunk_by(|a, b| a.1 == b.1);
    let samples = if runs().any(|run| run.len() > 2) {
        let mut edges = Vec::with_capacity(samples.len());
        for run in runs() {
            edges.push(run[0]);
            if run.len() > 1 {
                edges.push(run[run.len() - 1]);
            }
        }
        if edges.len() <= max_points {
            return edges;
        }
        compacted = edges;
        &compacted[..]
    } else {
        samples
    };
    // Preserve the range of each consecutive bucket in chronological order.
    // Repeatedly relaxing RDP tolerance can flatten oscillation to a single ramp.
    let interior = &samples[1..samples.len() - 1];
    let buckets = (max_points - 2) / 2;
    let mut out = Vec::with_capacity(max_points);
    out.push(samples[0]);
    if buckets == 0 {
        // One interior point: retain the largest deviation from the endpoint line.
        let (start, first) = samples[0];
        let (end, last) = samples[samples.len() - 1];
        let deviation = |p: &(BeatTime, f32)| {
            let t = (p.0.raw() - start.raw()) as f64 / (end.raw() - start.raw()) as f64;
            (f64::from(p.1 - first) - t * f64::from(last - first)).abs()
        };
        if let Some(point) = interior
            .iter()
            .max_by(|a, b| deviation(a).total_cmp(&deviation(b)))
        {
            out.push(*point);
        }
    } else {
        // A uniform rounded-up width can waste a third of the slots
        // when a curve barely exceeds the budget. Distribute the excess
        // evenly; an odd slot preserves the final approach to the endpoint.
        let (interior, tail) = interior.split_at(interior.len() - (max_points % 2));
        for i in 0..buckets {
            let bucket =
                &interior[i * interior.len() / buckets..(i + 1) * interior.len() / buckets];
            let (mut low, mut high) = (0, 0);
            for (i, &(_, v)) in bucket.iter().enumerate() {
                if v < bucket[low].1 {
                    low = i;
                }
                if v > bucket[high].1 {
                    high = i;
                }
            }
            out.push(bucket[low.min(high)]);
            if low == high {
                // Every bucket has at least two points. A flat bucket's
                // last point prevents an early ramp into the next one.
                out.push(bucket[bucket.len() - 1]);
            } else {
                out.push(bucket[low.max(high)]);
            }
        }
        out.extend_from_slice(tail);
    }
    out.push(samples[samples.len() - 1]);
    out
}

fn rdp_thin(points: &[(BeatTime, f32)], max_points: usize) -> Option<Vec<(BeatTime, f32)>> {
    // A balanced subdivision takes about log2(n) passes. Cap skewed splits.
    let mut visits = points.len() * 16;
    let mut remaining = max_points - 2;
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    let mut stack = vec![(0_usize, points.len() - 1)];

    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        visits = visits.checked_sub(end - start - 1)?;
        let (b0, v0) = points[start];
        let (b1, v1) = points[end];
        let span = b1.raw().saturating_sub(b0.raw()) as f64;
        let mut best_idx = None;
        let mut best_err = 0.0_f64;

        for (idx, &(b, v)) in points.iter().enumerate().take(end).skip(start + 1) {
            let expected = if span == 0.0 {
                f64::from(v0)
            } else {
                let t = b.raw().saturating_sub(b0.raw()) as f64 / span;
                f64::from(v0) + (f64::from(v1) - f64::from(v0)) * t
            };
            let err = (f64::from(v) - expected).abs();
            if err > best_err {
                best_err = err;
                best_idx = Some(idx);
            }
        }
        if best_err > f64::from(DEFAULT_THIN_EPSILON)
            && let Some(split) = best_idx
        {
            remaining = remaining.checked_sub(1)?;
            keep[split] = true;
            stack.push((start, split));
            stack.push((split, end));
        }
    }

    Some(
        points
            .iter()
            .enumerate()
            .filter_map(|(idx, &pt)| keep[idx].then_some(pt))
            .collect(),
    )
}
