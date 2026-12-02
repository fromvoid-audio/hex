//! Common control-thread history operations for capture and recording.
use std::collections::VecDeque;

/// Round elapsed performance time to the nearest content frame. Keep it
/// wide until the caller applies its timeline overflow policy.
pub(crate) fn elapsed_frames(ns: u64, sample_rate: u32) -> u128 {
    (u128::from(ns) * u128::from(sample_rate) + 500_000_000) / 1_000_000_000
}

/// Keep the newest events, preserving delivery order at equal timestamps.
/// Return the evicted event so MIDI can carry pedal state past the window.
pub(crate) fn insert<T>(
    events: &mut VecDeque<T>,
    event: T,
    limit: usize,
    timestamp: impl Fn(&T) -> u64,
) -> Option<T> {
    let time = timestamp(&event);
    let evicted = if events.len() == limit {
        if time < timestamp(&events[0]) {
            return None;
        }
        events.pop_front()
    } else {
        None
    };
    if events.back().is_some_and(|last| timestamp(last) > time) {
        let index = events.partition_point(|e| timestamp(e) <= time);
        events.insert(index, event);
    } else {
        events.push_back(event);
    }
    evicted
}

/// Recheck eligibility on every scan so undo or a device change takes effect.
/// Keep the common first match allocation-free, and resolve a missing target
/// only once even when a whole gesture survives its removal.
pub(crate) fn first_eligible<T: Ord + Copy>(
    targets: impl Iterator<Item = T>,
    mut eligible: impl FnMut(T) -> bool,
) -> Option<T> {
    let mut rejected = std::collections::BTreeSet::new();
    for target in targets {
        if rejected.contains(&target) {
            continue;
        }
        if eligible(target) {
            return Some(target);
        }
        rejected.insert(target);
    }
    None
}

/// Call only when advancing to a new timestamp. The most recent point
/// may still change if another controller reports at the same instant.
pub(crate) fn compact_expression_plateau<T>(
    samples: &mut Vec<T>,
    value: impl Fn(&T) -> hex_project::NoteExpression,
) {
    if let [.., a, b, c] = samples.as_slice()
        && value(a) == value(b)
        && value(b) == value(c)
    {
        samples.remove(samples.len() - 2);
    }
}

/// Projected offsets are relative to the gate. Equal offsets keep the last
/// controller value, even when the curve has reached its point limit.
pub(crate) fn expression_points(
    duration: u64,
    samples: impl ExactSizeIterator<Item = Result<(u64, hex_project::NoteExpression), &'static str>>,
) -> Result<Vec<hex_project::NoteExpressionPoint>, &'static str> {
    use hex_project::{BeatTime, MAX_NOTE_EXPRESSION_POINTS, NoteExpressionPoint};
    let mut points: Vec<NoteExpressionPoint> = Vec::new();
    points
        .try_reserve_exact(samples.len().min(MAX_NOTE_EXPRESSION_POINTS))
        .map_err(|_| "could not reserve captured midi expression points")?;
    for sample in samples {
        let (raw, expr) = sample?;
        let offset = BeatTime::from_raw(raw.min(duration));
        let point = NoteExpressionPoint {
            offset,
            pitch_offset_cents: expr.pitch_offset_cents,
            timbre: expr.timbre,
            pressure: expr.pressure,
        };
        if let Some(last) = points.last_mut() {
            if last.offset == offset {
                *last = point;
                continue;
            }
            if last.offset > offset {
                return Err("midi expression beat offsets are not ascending");
            }
        }
        if points.len() == MAX_NOTE_EXPRESSION_POINTS {
            return Err("too many captured expression points");
        }
        points.push(point);
    }
    Ok(points)
}
