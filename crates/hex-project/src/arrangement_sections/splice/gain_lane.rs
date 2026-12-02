//! Track gain-envelope base points and touch-automation span transforms for
//! arrangement section splices.

use super::Transform;
use crate::arrangement_sections::{BeatTime, Invalid, reorder};
use crate::{GainInterpolation, GainLane, GainPoint};
use std::collections::BTreeSet;

pub(in crate::arrangement_sections) fn transform_gain_lane(
    lane: &GainLane,
    fallback: f32,
    transform: Transform,
) -> Result<GainLane, Invalid> {
    let mut points: Vec<GainPoint> = Vec::new();
    let s = transform.start();
    let e = transform.end();
    let len = transform.length();
    if !lane.base().is_empty()
        || (matches!(transform, Transform::Insert { .. }) && !lane.spans().is_empty())
    {
        let mut beats: BTreeSet<_> = lane.base().iter().map(|p| p.beat).collect();
        beats.insert(BeatTime::ZERO);
        if matches!(transform, Transform::Insert { .. }) {
            beats.insert(s);
        } else {
            beats.extend([s, e]);
        }
        let mut transformed = Vec::<GainPoint>::new();
        let reserve_count = beats
            .len()
            .checked_mul(2)
            .and_then(|n| n.checked_add(2))
            .ok_or(Invalid("section gain point count overflow"))?;
        transformed
            .try_reserve_exact(reserve_count)
            .map_err(|_| Invalid("could not reserve section gain points"))?;
        for beat in beats {
            let (gain, outgoing) = reorder::base_value(lane.base(), fallback, beat, false);
            let incoming = reorder::base_value(lane.base(), fallback, beat, true).0;
            let original = GainPoint {
                incoming_gain: Some(incoming),
                beat,
                gain,
                outgoing,
            };
            match transform {
                Transform::Insert { .. } => {
                    let mapped = if beat < s {
                        beat
                    } else {
                        BeatTime::from_raw(
                            beat.raw()
                                .checked_add(len)
                                .ok_or(Invalid("gain point placement overflow"))?,
                        )
                    };
                    transformed.push(GainPoint {
                        beat: mapped,
                        ..original
                    });
                }
                Transform::Delete { .. } => {
                    if beat < s {
                        transformed.push(original);
                    } else if beat >= e {
                        transformed.push(GainPoint {
                            beat: BeatTime::from_raw(beat.raw() - len),
                            ..original
                        });
                    }
                }
                Transform::Duplicate { .. } => {
                    if beat < e {
                        transformed.push(original);
                    }
                    if s <= beat && beat < e {
                        transformed.push(GainPoint {
                            beat: BeatTime::from_raw(
                                beat.raw()
                                    .checked_add(len)
                                    .ok_or(Invalid("gain duplicate point overflow"))?,
                            ),
                            ..original
                        });
                    }
                    if beat >= e {
                        transformed.push(GainPoint {
                            beat: BeatTime::from_raw(
                                beat.raw()
                                    .checked_add(len)
                                    .ok_or(Invalid("gain suffix point overflow"))?,
                            ),
                            ..original
                        });
                    }
                }
            }
        }
        if matches!(transform, Transform::Insert { .. }) {
            let base_left = reorder::base_value(lane.base(), fallback, s, true).0;
            let before = BeatTime::from_raw(s.raw().saturating_sub(1));
            let held = lane.touch_gain_at(before).unwrap_or(base_left);
            transformed.push(GainPoint {
                beat: s,
                gain: held,
                outgoing: GainInterpolation::Step,
                incoming_gain: Some(base_left),
            });
            let (gain, outgoing) = reorder::base_value(lane.base(), fallback, s, false);
            transformed.push(GainPoint {
                beat: e,
                gain,
                outgoing,
                incoming_gain: Some(held),
            });
        } else if matches!(transform, Transform::Delete { .. }) {
            let (gain, outgoing) = reorder::base_value(lane.base(), fallback, e, false);
            let incoming = reorder::base_value(lane.base(), fallback, s, true).0;
            transformed.push(GainPoint {
                beat: s,
                gain,
                outgoing,
                incoming_gain: Some(incoming),
            });
        } else if matches!(transform, Transform::Duplicate { .. }) {
            let (gain, outgoing) = reorder::base_value(lane.base(), fallback, s, false);
            let incoming = reorder::base_value(lane.base(), fallback, e, true).0;
            transformed.push(GainPoint {
                beat: e,
                gain,
                outgoing,
                incoming_gain: Some(incoming),
            });
            let (gain, outgoing) = reorder::base_value(lane.base(), fallback, e, false);
            let incoming = reorder::base_value(lane.base(), fallback, e, true).0;
            transformed.push(GainPoint {
                beat: BeatTime::from_raw(
                    e.raw()
                        .checked_add(len)
                        .ok_or(Invalid("gain restore point overflow"))?,
                ),
                gain,
                outgoing,
                incoming_gain: Some(incoming),
            });
        }
        transformed.sort_by_key(|point| point.beat);
        points
            .try_reserve_exact(transformed.len())
            .map_err(|_| Invalid("could not reserve section gain result"))?;
        for point in transformed {
            if let Some(previous) = points.last_mut()
                && previous.beat == point.beat
            {
                // Synthetic seam points are appended after transformed source
                // points and deliberately replace their values at collisions.
                *previous = point;
            } else {
                points.push(point);
            }
        }
    }
    let mut spans = Vec::new();
    for span in lane.spans() {
        let end_cut = if matches!(transform, Transform::Insert { .. }) {
            s
        } else {
            e
        };
        let cuts = [
            span.start,
            s.clamp(span.start, span.end),
            end_cut.clamp(span.start, span.end),
            span.end,
        ];
        for pair in cuts.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let inside = s <= a && b <= e;
            if a == b || (inside && matches!(transform, Transform::Delete { .. })) {
                continue;
            }
            let duplicate = inside && matches!(transform, Transform::Duplicate { .. });
            let count = if duplicate { 2 } else { 1 };
            if spans.len() + count > crate::MAX_GAIN_TOUCH_SPANS_PER_TRACK {
                return Err(Invalid("gain touch span limit reached"));
            }
            spans
                .try_reserve(count)
                .map_err(|_| Invalid("could not reserve section gain touch spans"))?;
            let fragment = span.fragment(a, b)?;
            let destination = if duplicate {
                spans.push(fragment.clone());
                BeatTime::from_raw(
                    a.raw()
                        .checked_add(len)
                        .ok_or(Invalid("touch duplicate start overflow"))?,
                )
            } else {
                transform.map_position(a)?
            };
            spans.push(fragment.placed(destination)?);
        }
    }
    spans.sort_by_key(|span| span.start);
    GainLane::new(points, spans, lane.recording_epoch())
}
