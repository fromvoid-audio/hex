//! Track gain-lane capture, clear, overwrite, prefix-slicing, and gap insertion.
use super::map_relative_beat;
use crate::arrangement_sections::gain_base_value;
use crate::{
    BeatTime, GainInterpolation, GainLane, GainPoint, GainTouchSpan, Invalid,
    MAX_GAIN_TOUCH_SPANS_PER_TRACK,
};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
pub(super) struct CapturedGainLane {
    pub(super) base: Option<CapturedGainBase>,
    pub(super) spans: Vec<GainTouchSpan>,
}

#[derive(Clone, Debug)]
pub(super) struct CapturedGainBase {
    pub(super) start_gain: f32,
    pub(super) start_outgoing: GainInterpolation,
    pub(super) end_incoming: f32,
    pub(super) interior: Vec<GainPoint>,
}

pub(super) fn simplify_gain_seam(incoming: f32, outgoing: f32) -> Option<f32> {
    (incoming.to_bits() != outgoing.to_bits()).then_some(incoming)
}

pub(super) fn slice_captured_gain_lane(
    gain: &CapturedGainLane,
    src_len_raw: u64,
    limit: BeatTime,
) -> Result<CapturedGainLane, Invalid> {
    let base = gain.base.as_ref().map(|base| {
        let end_incoming = eval_captured_gain_base(base, src_len_raw, limit);
        let interior = base
            .interior
            .iter()
            .copied()
            .filter(|point| point.beat < limit)
            .collect();
        CapturedGainBase {
            start_gain: base.start_gain,
            start_outgoing: base.start_outgoing,
            end_incoming,
            interior,
        }
    });
    let mut spans = Vec::new();
    for span in &gain.spans {
        let b = span.end.min(limit);
        if span.start < b {
            spans
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve sliced gain touch spans"))?;
            spans.push(span.fragment(span.start, b)?);
        }
    }
    Ok(CapturedGainLane { base, spans })
}

fn eval_captured_gain_base(base: &CapturedGainBase, src_len_raw: u64, at: BeatTime) -> f32 {
    let mut prev_beat = BeatTime::ZERO;
    let mut prev_gain = base.start_gain;
    let mut prev_out = base.start_outgoing;
    for point in &base.interior {
        if point.beat < at {
            prev_beat = point.beat;
            prev_gain = point.gain;
            prev_out = point.outgoing;
        } else if point.beat == at {
            return if prev_out == GainInterpolation::Step {
                prev_gain
            } else {
                point.incoming_gain.unwrap_or(point.gain)
            };
        } else {
            return if prev_out == GainInterpolation::Step {
                prev_gain
            } else {
                let span = point.beat.raw().saturating_sub(prev_beat.raw());
                if span == 0 {
                    prev_gain
                } else {
                    let frac = (at.raw() - prev_beat.raw()) as f64 / span as f64;
                    let right = point.incoming_gain.unwrap_or(point.gain);
                    (f64::from(prev_gain) + (f64::from(right) - f64::from(prev_gain)) * frac) as f32
                }
            };
        }
    }
    if prev_out == GainInterpolation::Step {
        prev_gain
    } else {
        let span = src_len_raw.saturating_sub(prev_beat.raw());
        if span == 0 {
            base.end_incoming
        } else {
            let frac = (at.raw().saturating_sub(prev_beat.raw())) as f64 / span as f64;
            (f64::from(prev_gain) + (f64::from(base.end_incoming) - f64::from(prev_gain)) * frac)
                as f32
        }
    }
}

pub(super) fn capture_gain_lane(
    lane: &GainLane,
    fallback: f32,
    start: BeatTime,
    end: BeatTime,
) -> Result<CapturedGainLane, Invalid> {
    let base = if lane.base().is_empty() {
        None
    } else {
        let (start_gain, start_outgoing) = gain_base_value(lane.base(), fallback, start, false);
        let end_incoming = gain_base_value(lane.base(), fallback, end, true).0;
        let first = lane.base().partition_point(|point| point.beat <= start);
        let last = lane.base().partition_point(|point| point.beat < end);
        let mut interior = Vec::new();
        interior
            .try_reserve_exact(last.saturating_sub(first))
            .map_err(|_| Invalid("could not reserve captured gain points"))?;
        for point in &lane.base()[first..last] {
            interior.push(GainPoint {
                beat: BeatTime::from_raw(
                    point
                        .beat
                        .raw()
                        .checked_sub(start.raw())
                        .ok_or(Invalid("captured gain point underflow"))?,
                ),
                ..*point
            });
        }
        Some(CapturedGainBase {
            start_gain,
            start_outgoing,
            end_incoming,
            interior,
        })
    };

    let mut spans = Vec::new();
    for span in lane.spans() {
        let a = span.start.max(start);
        let b = span.end.min(end);
        if a >= b {
            continue;
        }
        let relative_start = BeatTime::from_raw(a.raw() - start.raw());
        let fragment = span.fragment(a, b)?.placed(relative_start)?;
        spans
            .try_reserve(1)
            .map_err(|_| Invalid("could not reserve captured gain touch spans"))?;
        spans.push(fragment);
    }

    Ok(CapturedGainLane { base, spans })
}

fn clear_gain_base(
    base: &[GainPoint],
    fallback: f32,
    start: BeatTime,
    end: BeatTime,
) -> Result<Vec<GainPoint>, Invalid> {
    if base.is_empty() {
        return Ok(Vec::new());
    }
    let prefix_end = base.partition_point(|point| point.beat < start);
    let suffix_start = base.partition_point(|point| point.beat <= end);
    let has_prefix = prefix_end > 0;
    let has_suffix = suffix_start < base.len()
        || base
            .get(prefix_end..suffix_start)
            .is_some_and(|mid| mid.iter().any(|point| point.beat == end));

    if !has_prefix && !has_suffix {
        return Ok(Vec::new());
    }

    let mut points = Vec::new();
    points
        .try_reserve(prefix_end + (base.len() - suffix_start) + 2)
        .map_err(|_| Invalid("could not reserve cleared gain points"))?;
    points.extend_from_slice(&base[..prefix_end]);

    if has_prefix && has_suffix {
        let left_val = gain_base_value(base, fallback, start, true).0;
        points.push(GainPoint {
            incoming_gain: None,
            beat: start,
            gain: left_val,
            outgoing: GainInterpolation::Step,
        });
        let (right_val, right_out) = gain_base_value(base, fallback, end, false);
        points.push(GainPoint {
            incoming_gain: simplify_gain_seam(left_val, right_val),
            beat: end,
            gain: right_val,
            outgoing: right_out,
        });
    } else if has_prefix {
        let left_val = gain_base_value(base, fallback, start, true).0;
        let needs_hold = points
            .last()
            .is_some_and(|last| last.outgoing != GainInterpolation::Step || last.gain != left_val);
        if needs_hold {
            points.push(GainPoint {
                incoming_gain: None,
                beat: start,
                gain: left_val,
                outgoing: GainInterpolation::Step,
            });
        }
    } else {
        // Only suffix points exist at or after `end`.
        let (right_val, right_out) = gain_base_value(base, fallback, end, false);
        let left_val = gain_base_value(base, fallback, start, true).0;
        let incoming = if start > BeatTime::ZERO && left_val.to_bits() != right_val.to_bits() {
            points.push(GainPoint {
                incoming_gain: None,
                beat: BeatTime::ZERO,
                gain: left_val,
                outgoing: GainInterpolation::Step,
            });
            simplify_gain_seam(left_val, right_val)
        } else {
            None
        };
        points.push(GainPoint {
            incoming_gain: incoming,
            beat: end,
            gain: right_val,
            outgoing: right_out,
        });
    }

    points.extend_from_slice(&base[suffix_start..]);
    Ok(points)
}

fn clear_gain_spans(
    spans: &[GainTouchSpan],
    start: BeatTime,
    end: BeatTime,
) -> Result<Vec<GainTouchSpan>, Invalid> {
    let mut kept = Vec::new();
    for span in spans {
        if span.end <= start || span.start >= end {
            kept.try_reserve(1)
                .map_err(|_| Invalid("could not reserve gain touch spans"))?;
            kept.push(span.clone());
        } else {
            if span.start < start {
                kept.try_reserve(1)
                    .map_err(|_| Invalid("could not reserve gain touch spans"))?;
                kept.push(span.fragment(span.start, start)?);
            }
            if span.end > end {
                kept.try_reserve(1)
                    .map_err(|_| Invalid("could not reserve gain touch spans"))?;
                kept.push(span.fragment(end, span.end)?);
            }
        }
    }
    if kept.len() > MAX_GAIN_TOUCH_SPANS_PER_TRACK {
        return Err(Invalid("gain touch span limit reached"));
    }
    Ok(kept)
}

pub(super) fn clear_gain_lane(
    lane: &GainLane,
    fallback: f32,
    start: BeatTime,
    end: BeatTime,
) -> Result<GainLane, Invalid> {
    let points = clear_gain_base(lane.base(), fallback, start, end)?;
    let spans = clear_gain_spans(lane.spans(), start, end)?;
    GainLane::new(points, spans, lane.recording_epoch())
}

pub(super) fn overwrite_gain_lane(
    lane: &GainLane,
    fallback: f32,
    captured: &CapturedGainLane,
    src_len_raw: u64,
    dst_start: BeatTime,
    dst_end: BeatTime,
) -> Result<GainLane, Invalid> {
    let dst_len_raw = dst_end.raw() - dst_start.raw();

    let points = match &captured.base {
        None => clear_gain_base(lane.base(), fallback, dst_start, dst_end)?,
        Some(cp) => {
            let existing = lane.base();
            let mut result = Vec::new();
            result
                .try_reserve(existing.len() + cp.interior.len() + 4)
                .map_err(|_| Invalid("could not reserve overwritten gain points"))?;

            if existing.is_empty() {
                if dst_start > BeatTime::ZERO && fallback.to_bits() != cp.start_gain.to_bits() {
                    result.push(GainPoint {
                        incoming_gain: None,
                        beat: BeatTime::ZERO,
                        gain: fallback,
                        outgoing: GainInterpolation::Step,
                    });
                }
                result.push(GainPoint {
                    incoming_gain: if dst_start > BeatTime::ZERO {
                        simplify_gain_seam(fallback, cp.start_gain)
                    } else {
                        None
                    },
                    beat: dst_start,
                    gain: cp.start_gain,
                    outgoing: cp.start_outgoing,
                });
            } else {
                let prefix_end = existing.partition_point(|point| point.beat < dst_start);
                result.extend_from_slice(&existing[..prefix_end]);
                let incoming = if dst_start > BeatTime::ZERO {
                    let left_val = gain_base_value(existing, fallback, dst_start, true).0;
                    if prefix_end == 0 && left_val.to_bits() != cp.start_gain.to_bits() {
                        result.push(GainPoint {
                            incoming_gain: None,
                            beat: BeatTime::ZERO,
                            gain: left_val,
                            outgoing: GainInterpolation::Step,
                        });
                    }
                    simplify_gain_seam(left_val, cp.start_gain)
                } else {
                    None
                };
                result.push(GainPoint {
                    incoming_gain: incoming,
                    beat: dst_start,
                    gain: cp.start_gain,
                    outgoing: cp.start_outgoing,
                });
            }

            for point in &cp.interior {
                let mapped =
                    map_relative_beat(point.beat.raw(), src_len_raw, dst_start, dst_len_raw)?;
                if mapped <= dst_start || mapped >= dst_end {
                    continue;
                }
                if let Some(last) = result.last_mut()
                    && last.beat == mapped
                {
                    *last = GainPoint {
                        incoming_gain: last.incoming_gain,
                        beat: mapped,
                        gain: point.gain,
                        outgoing: point.outgoing,
                    };
                } else {
                    result.push(GainPoint {
                        beat: mapped,
                        ..*point
                    });
                }
            }

            if existing.is_empty() {
                let needs_close = cp.end_incoming.to_bits() != fallback.to_bits()
                    || result
                        .last()
                        .is_some_and(|last| last.outgoing != GainInterpolation::Step);
                if needs_close {
                    result.push(GainPoint {
                        incoming_gain: simplify_gain_seam(cp.end_incoming, fallback),
                        beat: dst_end,
                        gain: fallback,
                        outgoing: GainInterpolation::Step,
                    });
                }
            } else {
                let suffix_start = existing.partition_point(|point| point.beat <= dst_end);
                let (right_val, right_out) = gain_base_value(existing, fallback, dst_end, false);
                result.push(GainPoint {
                    incoming_gain: simplify_gain_seam(cp.end_incoming, right_val),
                    beat: dst_end,
                    gain: right_val,
                    outgoing: right_out,
                });
                result.extend_from_slice(&existing[suffix_start..]);
            }

            result
        }
    };

    let mut spans = clear_gain_spans(lane.spans(), dst_start, dst_end)?;
    let mut epoch = lane.recording_epoch();
    if !captured.spans.is_empty() {
        let mut next_fresh_epoch = epoch;
        for span in &captured.spans {
            next_fresh_epoch = next_fresh_epoch.max(span.context.recording_epoch);
        }
        // Remap any incoming epoch whose context collides with an existing span
        // on this destination track (or exceeds the lane epoch).
        let mut epoch_remap = BTreeMap::<u64, u64>::new();
        for span in &captured.spans {
            let orig_epoch = span.context.recording_epoch;
            let assigned = if let Some(&mapped) = epoch_remap.get(&orig_epoch) {
                mapped
            } else {
                let conflicts = spans.iter().any(|existing| {
                    existing.context.recording_epoch == orig_epoch
                        && existing.context != span.context
                });
                let chosen = if conflicts {
                    next_fresh_epoch = next_fresh_epoch
                        .checked_add(1)
                        .ok_or(Invalid("gain touch recording epoch overflow"))?;
                    next_fresh_epoch
                } else {
                    orig_epoch
                };
                epoch_remap.insert(orig_epoch, chosen);
                chosen
            };
            epoch = epoch.max(assigned);

            // Clamp fragment length if tempo changes made the destination beat
            // span shorter than the captured span so `GainTouchSpan::validate`
            // keeps exact step provenance.
            let max_end = BeatTime::from_raw(dst_len_raw);
            if span.start >= max_end {
                continue;
            }
            let clamped = if span.end > max_end {
                span.fragment(span.start, max_end)?
            } else {
                span.clone()
            };
            let placed_start = dst_start
                .raw()
                .checked_add(clamped.start.raw())
                .map(BeatTime::from_raw)
                .ok_or(Invalid("gain touch placement overflow"))?;
            let mut placed = clamped.placed(placed_start)?;
            placed.context.recording_epoch = assigned;
            if spans.len() >= MAX_GAIN_TOUCH_SPANS_PER_TRACK {
                return Err(Invalid("gain touch span limit reached"));
            }
            spans
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve gain touch spans"))?;
            spans.push(placed);
        }
        spans.sort_by_key(|span| span.start);
    }

    GainLane::new(points, spans, epoch)
}

pub(super) fn insert_gap_gain_lane(
    lane: &GainLane,
    fallback: f32,
    at_beat: BeatTime,
    gap_raw: u64,
) -> Result<GainLane, Invalid> {
    let end_beat = BeatTime::from_raw(
        at_beat
            .raw()
            .checked_add(gap_raw)
            .ok_or(Invalid("gain gap end overflow"))?,
    );
    let points = if lane.base().is_empty() {
        Vec::new()
    } else {
        let base = lane.base();
        let split = base.partition_point(|point| point.beat < at_beat);
        let mut result = Vec::new();
        result
            .try_reserve(base.len() + 2)
            .map_err(|_| Invalid("could not reserve shifted gain points"))?;
        result.extend_from_slice(&base[..split]);

        let crosses =
            split > 0 && split < base.len() && base[split - 1].outgoing != GainInterpolation::Step;
        if crosses {
            let left_val = gain_base_value(base, fallback, at_beat, true).0;
            result.push(GainPoint {
                incoming_gain: None,
                beat: at_beat,
                gain: left_val,
                outgoing: GainInterpolation::Step,
            });
            if base[split].beat > at_beat {
                let (right_val, right_out) = gain_base_value(base, fallback, at_beat, false);
                result.push(GainPoint {
                    incoming_gain: simplify_gain_seam(left_val, right_val),
                    beat: end_beat,
                    gain: right_val,
                    outgoing: right_out,
                });
            }
        }

        for point in &base[split..] {
            let shifted = BeatTime::from_raw(
                point
                    .beat
                    .raw()
                    .checked_add(gap_raw)
                    .ok_or(Invalid("shifted gain point overflow"))?,
            );
            result.push(GainPoint {
                beat: shifted,
                ..*point
            });
        }
        result
    };

    let mut spans = Vec::new();
    for span in lane.spans() {
        if span.end <= at_beat {
            spans
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve shifted gain touch spans"))?;
            spans.push(span.clone());
        } else if span.start >= at_beat {
            let dest = BeatTime::from_raw(
                span.start
                    .raw()
                    .checked_add(gap_raw)
                    .ok_or(Invalid("shifted gain touch span overflow"))?,
            );
            spans
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve shifted gain touch spans"))?;
            spans.push(span.clone().placed(dest)?);
        } else {
            if spans.len() + 2 > MAX_GAIN_TOUCH_SPANS_PER_TRACK {
                return Err(Invalid("gain touch span limit reached"));
            }
            spans
                .try_reserve(2)
                .map_err(|_| Invalid("could not reserve split gain touch spans"))?;
            spans.push(span.fragment(span.start, at_beat)?);
            spans.push(span.fragment(at_beat, span.end)?.placed(end_beat)?);
        }
    }

    GainLane::new(points, spans, lane.recording_epoch())
}

// ---------------------------------------------------------------------------
// 2. Track MixerAutomationLane transforms (balance, mute, sends)
// ---------------------------------------------------------------------------
