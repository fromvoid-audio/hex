//! Range algebra, validation, and song-wide splice/reorder/clipboard transforms
//! for track focal mark intervals.
use super::{FocalRange, FocalRangeSnapshot, FocalSplice, MAX_FOCAL_RANGES_PER_TRACK};
use crate::{BeatTime, Invalid, MarkTypeId};
use std::{collections::BTreeSet, sync::Arc};

pub(super) fn is_covered_by_mark_type(
    ranges: &[FocalRange],
    start: BeatTime,
    end: BeatTime,
    mark_type: MarkTypeId,
) -> bool {
    let index = ranges.partition_point(|range| range.end <= start);
    ranges.get(index).is_some_and(|range| {
        range.start <= start && end <= range.end && range.mark_type == mark_type
    })
}

pub(super) fn paint_range(
    current: &[FocalRange],
    range: FocalRange,
) -> Result<Arc<[FocalRange]>, Invalid> {
    let mut out = Vec::new();
    out.try_reserve(current.len().saturating_add(2))
        .map_err(|_| Invalid("could not reserve track focal ranges"))?;

    let mut inserted = false;
    let push_coalesced = |out: &mut Vec<FocalRange>, item: FocalRange| {
        if let Some(last) = out.last_mut()
            && last.end == item.start
            && last.mark_type == item.mark_type
        {
            last.end = item.end;
        } else {
            out.push(item);
        }
    };

    for &existing in current {
        if existing.end <= range.start {
            push_coalesced(&mut out, existing);
            continue;
        }
        if !inserted && existing.start >= range.end {
            push_coalesced(&mut out, range);
            inserted = true;
        }
        if existing.start >= range.end {
            push_coalesced(&mut out, existing);
            continue;
        }
        if existing.start < range.start {
            push_coalesced(
                &mut out,
                FocalRange {
                    start: existing.start,
                    end: range.start,
                    mark_type: existing.mark_type,
                },
            );
        }
        if !inserted {
            push_coalesced(&mut out, range);
            inserted = true;
        }
        if range.end < existing.end {
            push_coalesced(
                &mut out,
                FocalRange {
                    start: range.end,
                    end: existing.end,
                    mark_type: existing.mark_type,
                },
            );
        }
    }
    if !inserted {
        push_coalesced(&mut out, range);
    }

    if out.len() > MAX_FOCAL_RANGES_PER_TRACK {
        return Err(Invalid("track focal range limit reached"));
    }
    Ok(out.into())
}

pub(super) fn subtract_span(
    current: &[FocalRange],
    start: BeatTime,
    end: BeatTime,
) -> Result<(Arc<[FocalRange]>, bool), Invalid> {
    let mut ranges = Vec::new();
    ranges
        .try_reserve(current.len().saturating_add(1))
        .map_err(|_| Invalid("could not reserve track focal ranges"))?;
    let mut changed = false;
    for &existing in current {
        if existing.end <= start || existing.start >= end {
            ranges.push(existing);
            continue;
        }
        changed = true;
        if existing.start < start {
            ranges.push(FocalRange {
                start: existing.start,
                end: start,
                mark_type: existing.mark_type,
            });
        }
        if end < existing.end {
            ranges.push(FocalRange {
                start: end,
                end: existing.end,
                mark_type: existing.mark_type,
            });
        }
    }
    if ranges.len() > MAX_FOCAL_RANGES_PER_TRACK {
        return Err(Invalid("track focal range limit reached"));
    }
    Ok((ranges.into(), changed))
}

fn normalize_ranges(mut ranges: Vec<FocalRange>) -> Result<Arc<[FocalRange]>, Invalid> {
    if ranges.is_empty() {
        return Ok(Arc::default());
    }
    ranges.sort_by_key(|range| (range.start, range.end));
    let mut merged: Vec<FocalRange> = Vec::new();
    merged
        .try_reserve(ranges.len())
        .map_err(|_| Invalid("could not reserve normalized track focal ranges"))?;
    for range in ranges {
        if let Some(last) = merged.last_mut() {
            if last.end > range.start {
                if last.mark_type == range.mark_type {
                    last.end = last.end.max(range.end);
                    continue;
                }
                return Err(Invalid("overlapping track marks of different types"));
            }
            if last.end == range.start && last.mark_type == range.mark_type {
                last.end = range.end;
                continue;
            }
        }
        merged.push(range);
    }
    if merged.len() > MAX_FOCAL_RANGES_PER_TRACK {
        return Err(Invalid("track focal range limit reached"));
    }
    Ok(merged.into())
}

pub(crate) fn validate_ranges(
    ranges: &[FocalRange],
    valid_mark_types: &BTreeSet<u64>,
) -> Result<(), Invalid> {
    if ranges.len() > MAX_FOCAL_RANGES_PER_TRACK {
        return Err(Invalid(
            "track focal ranges must be bounded, sorted and disjoint",
        ));
    }
    for range in ranges {
        if range.start >= range.end {
            return Err(Invalid("focal range must be non-empty"));
        }
        if !valid_mark_types.contains(&range.mark_type.value()) {
            return Err(Invalid("track focal range references unknown mark type"));
        }
    }
    if ranges.windows(2).any(|pair| {
        pair[0].end > pair[1].start
            || (pair[0].end == pair[1].start && pair[0].mark_type == pair[1].mark_type)
    }) {
        return Err(Invalid(
            "track focal ranges must be bounded, sorted and disjoint",
        ));
    }
    Ok(())
}

pub(crate) fn snapshot_ranges(
    ranges: Vec<FocalRangeSnapshot>,
    valid_mark_types: &BTreeSet<u64>,
) -> Result<Arc<[FocalRange]>, Invalid> {
    if ranges.is_empty() {
        return Err(Invalid("track focal range snapshot entry cannot be empty"));
    }
    if ranges.len() > MAX_FOCAL_RANGES_PER_TRACK {
        return Err(Invalid(
            "track focal ranges must be bounded, sorted and disjoint",
        ));
    }
    let mut converted = Vec::with_capacity(ranges.len());
    for entry in ranges {
        if !valid_mark_types.contains(&entry.mark_type) {
            return Err(Invalid("track focal range references unknown mark type"));
        }
        converted.push(FocalRange::new(
            entry.start,
            entry.end,
            MarkTypeId(entry.mark_type),
        )?);
    }
    validate_ranges(&converted, valid_mark_types)?;
    Ok(converted.into())
}

pub(crate) fn transform_for_splice(
    current: &[FocalRange],
    start: BeatTime,
    end: BeatTime,
    kind: FocalSplice,
) -> Result<Arc<[FocalRange]>, Invalid> {
    if current.is_empty() {
        return Ok(Arc::default());
    }
    let mut out = Vec::new();
    match kind {
        FocalSplice::Insert { length } => {
            for &range in current {
                if range.end <= start {
                    out.push(range);
                } else if range.start >= start {
                    let s = range
                        .start
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("focal range insertion start overflow"))?;
                    let e = range
                        .end
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("focal range insertion end overflow"))?;
                    out.push(FocalRange::new(
                        BeatTime::from_raw(s),
                        BeatTime::from_raw(e),
                        range.mark_type,
                    )?);
                } else {
                    out.push(FocalRange::new(range.start, start, range.mark_type)?);
                    let s = start
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("focal range insertion split start overflow"))?;
                    let e = range
                        .end
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("focal range insertion split end overflow"))?;
                    out.push(FocalRange::new(
                        BeatTime::from_raw(s),
                        BeatTime::from_raw(e),
                        range.mark_type,
                    )?);
                }
            }
        }
        FocalSplice::Delete => {
            let length = end
                .raw()
                .checked_sub(start.raw())
                .ok_or(Invalid("focal range deletion length underflow"))?;
            for &range in current {
                if range.end <= start {
                    out.push(range);
                } else if range.start >= end {
                    let s = range
                        .start
                        .raw()
                        .checked_sub(length)
                        .ok_or(Invalid("focal range deletion start underflow"))?;
                    let e = range
                        .end
                        .raw()
                        .checked_sub(length)
                        .ok_or(Invalid("focal range deletion end underflow"))?;
                    out.push(FocalRange::new(
                        BeatTime::from_raw(s),
                        BeatTime::from_raw(e),
                        range.mark_type,
                    )?);
                } else {
                    if range.start < start {
                        out.push(FocalRange::new(range.start, start, range.mark_type)?);
                    }
                    if range.end > end {
                        let e = range
                            .end
                            .raw()
                            .checked_sub(length)
                            .ok_or(Invalid("focal range deletion suffix end underflow"))?;
                        out.push(FocalRange::new(
                            start,
                            BeatTime::from_raw(e),
                            range.mark_type,
                        )?);
                    }
                }
            }
        }
        FocalSplice::Duplicate => {
            let length = end
                .raw()
                .checked_sub(start.raw())
                .ok_or(Invalid("focal range duplication length underflow"))?;
            let shifted = transform_for_splice(current, end, end, FocalSplice::Insert { length })?;
            out.extend_from_slice(&shifted);
            for &range in current {
                let a = range.start.max(start);
                let b = range.end.min(end);
                if a < b {
                    let s = a
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("focal range duplicate start overflow"))?;
                    let e = b
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("focal range duplicate end overflow"))?;
                    out.push(FocalRange::new(
                        BeatTime::from_raw(s),
                        BeatTime::from_raw(e),
                        range.mark_type,
                    )?);
                }
            }
        }
    }
    normalize_ranges(out)
}

pub(crate) fn transform_for_reorder(
    current: &[FocalRange],
    cuts: &[BeatTime],
    map_beat: impl Fn(BeatTime) -> Result<BeatTime, Invalid>,
) -> Result<Arc<[FocalRange]>, Invalid> {
    if current.is_empty() {
        return Ok(Arc::default());
    }
    let mut out = Vec::new();
    for &range in current {
        let mut points = vec![range.start, range.end];
        points.extend(
            cuts.iter()
                .copied()
                .filter(|&beat| range.start < beat && beat < range.end),
        );
        points.sort();
        points.dedup();
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let destination = map_beat(a)?;
            let end = destination
                .raw()
                .checked_add(b.raw() - a.raw())
                .ok_or(Invalid("focal range reorder end overflow"))?;
            out.push(FocalRange::new(
                destination,
                BeatTime::from_raw(end),
                range.mark_type,
            )?);
        }
    }
    normalize_ranges(out)
}

pub(crate) fn capture_ranges(
    current: &[FocalRange],
    start: BeatTime,
    end: BeatTime,
) -> Vec<FocalRange> {
    let mut captured = Vec::new();
    for &range in current {
        let a = range.start.max(start);
        let b = range.end.min(end);
        if a < b {
            captured.push(FocalRange {
                start: BeatTime::from_raw(a.raw() - start.raw()),
                end: BeatTime::from_raw(b.raw() - start.raw()),
                mark_type: range.mark_type,
            });
        }
    }
    captured
}

pub(crate) fn splice_captured(
    current: &[FocalRange],
    at: BeatTime,
    length: u64,
    captured: &[FocalRange],
    valid_mark_types: &BTreeSet<MarkTypeId>,
) -> Result<Arc<[FocalRange]>, Invalid> {
    if current.is_empty() && captured.is_empty() {
        return Ok(Arc::default());
    }
    let shifted = transform_for_splice(current, at, at, FocalSplice::Insert { length })?;
    let mut out = Vec::new();
    out.try_reserve(shifted.len().saturating_add(captured.len()))
        .map_err(|_| Invalid("could not reserve pasted track focal ranges"))?;
    out.extend_from_slice(&shifted);
    for &range in captured {
        if !valid_mark_types.contains(&range.mark_type) {
            continue;
        }
        let s = at
            .raw()
            .checked_add(range.start.raw())
            .ok_or(Invalid("pasted focal range start overflow"))?;
        let e = at
            .raw()
            .checked_add(range.end.raw())
            .ok_or(Invalid("pasted focal range end overflow"))?;
        out.push(FocalRange::new(
            BeatTime::from_raw(s),
            BeatTime::from_raw(e),
            range.mark_type,
        )?);
    }
    normalize_ranges(out)
}
