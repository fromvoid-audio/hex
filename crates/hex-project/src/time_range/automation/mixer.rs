//! Track mixer automation (balance, mute, return sends) capture, clear,
//! overwrite, prefix-slicing, and gap insertion.
use super::map_relative_beat;
use crate::device_automation::AutomationInterpolation;
use crate::{
    BeatTime, Invalid, MAX_MIXER_AUTOMATION_POINTS_PER_LANE, MixerAutomationLane,
    MixerAutomationPoint, MixerLaneTarget, ReturnId, validate_mixer_points,
};
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub(super) struct CapturedMixerLane {
    pub(super) start_value: f32,
    pub(super) start_outgoing: AutomationInterpolation,
    pub(super) end_incoming: f32,
    pub(super) interior: Vec<MixerAutomationPoint>,
}

pub(super) fn slice_captured_mixer_lane(
    lane: &CapturedMixerLane,
    src_len_raw: u64,
    limit: BeatTime,
) -> CapturedMixerLane {
    let mut prev_beat = BeatTime::ZERO;
    let mut prev_val = lane.start_value;
    let mut prev_out = lane.start_outgoing;
    let mut end_incoming = None;
    for point in &lane.interior {
        if point.beat < limit {
            prev_beat = point.beat;
            prev_val = point.value;
            prev_out = point.outgoing;
        } else if point.beat == limit {
            end_incoming = Some(if prev_out == AutomationInterpolation::Step {
                prev_val
            } else {
                point.value
            });
            break;
        } else {
            end_incoming = Some(if prev_out == AutomationInterpolation::Step {
                prev_val
            } else {
                let span = point.beat.raw().saturating_sub(prev_beat.raw());
                if span == 0 {
                    prev_val
                } else {
                    let frac = (limit.raw() - prev_beat.raw()) as f64 / span as f64;
                    prev_out.interpolate(f64::from(prev_val), f64::from(point.value), frac) as f32
                }
            });
            break;
        }
    }
    let end_incoming = end_incoming.unwrap_or_else(|| {
        if prev_out == AutomationInterpolation::Step {
            prev_val
        } else {
            let span = src_len_raw.saturating_sub(prev_beat.raw());
            if span == 0 {
                lane.end_incoming
            } else {
                let frac = (limit.raw().saturating_sub(prev_beat.raw())) as f64 / span as f64;
                prev_out.interpolate(f64::from(prev_val), f64::from(lane.end_incoming), frac) as f32
            }
        }
    });
    CapturedMixerLane {
        start_value: lane.start_value,
        start_outgoing: lane.start_outgoing,
        end_incoming,
        interior: lane
            .interior
            .iter()
            .copied()
            .filter(|point| point.beat < limit)
            .collect(),
    }
}

fn mixer_sample(
    points: &[MixerAutomationPoint],
    beat: BeatTime,
    incoming: bool,
) -> Option<(f32, AutomationInterpolation)> {
    let first = points.first()?;
    let next = if incoming {
        points.partition_point(|point| point.beat < beat)
    } else {
        points.partition_point(|point| point.beat <= beat)
    };
    if next == 0 {
        return Some((first.value, AutomationInterpolation::Step));
    }
    let left = &points[next - 1];
    if beat == left.beat {
        return Some((left.value, left.outgoing));
    }
    let Some(right) = points.get(next) else {
        return Some((left.value, AutomationInterpolation::Step));
    };
    if left.outgoing == AutomationInterpolation::Step {
        return Some((left.value, left.outgoing));
    }
    let span = right.beat.raw().checked_sub(left.beat.raw())?;
    if span == 0 {
        return Some((left.value, left.outgoing));
    }
    let elapsed = beat.raw().checked_sub(left.beat.raw())?;
    let fraction = elapsed as f64 / span as f64;
    let value =
        left.outgoing
            .interpolate(f64::from(left.value), f64::from(right.value), fraction) as f32;
    Some((value, left.outgoing))
}

fn push_mixer_seam(
    points: &mut Vec<MixerAutomationPoint>,
    seam: BeatTime,
    incoming: f32,
    outgoing_val: f32,
    outgoing_mode: AutomationInterpolation,
) {
    if let Some(last) = points.last()
        && last.outgoing != AutomationInterpolation::Step
        && incoming.to_bits() != outgoing_val.to_bits()
        && let Some(prev_tick) = seam.raw().checked_sub(1)
        && prev_tick > last.beat.raw()
    {
        points.push(MixerAutomationPoint {
            beat: BeatTime::from_raw(prev_tick),
            value: incoming,
            outgoing: AutomationInterpolation::Step,
        });
    }
    if let Some(last) = points.last_mut()
        && last.beat == seam
    {
        last.value = outgoing_val;
        last.outgoing = outgoing_mode;
    } else {
        points.push(MixerAutomationPoint {
            beat: seam,
            value: outgoing_val,
            outgoing: outgoing_mode,
        });
    }
}

pub(super) fn capture_mixer_lane(
    lane: &MixerAutomationLane,
    start: BeatTime,
    end: BeatTime,
) -> Result<Option<CapturedMixerLane>, Invalid> {
    if lane.is_empty() {
        return Ok(None);
    }
    let (start_value, start_outgoing) = mixer_sample(lane.points(), start, false)
        .ok_or(Invalid("missing mixer automation capture start"))?;
    let (end_incoming, _) = mixer_sample(lane.points(), end, true)
        .ok_or(Invalid("missing mixer automation capture end"))?;
    let first = lane.points().partition_point(|point| point.beat <= start);
    let last = lane.points().partition_point(|point| point.beat < end);
    let mut interior = Vec::new();
    interior
        .try_reserve_exact(last.saturating_sub(first))
        .map_err(|_| Invalid("could not reserve captured mixer points"))?;
    for point in &lane.points()[first..last] {
        interior.push(MixerAutomationPoint {
            beat: BeatTime::from_raw(
                point
                    .beat
                    .raw()
                    .checked_sub(start.raw())
                    .ok_or(Invalid("captured mixer point underflow"))?,
            ),
            ..*point
        });
    }
    Ok(Some(CapturedMixerLane {
        start_value,
        start_outgoing,
        end_incoming,
        interior,
    }))
}

pub(super) fn clear_mixer_lane(
    lane: &MixerAutomationLane,
    target: MixerLaneTarget,
    start: BeatTime,
    end: BeatTime,
) -> Result<MixerAutomationLane, Invalid> {
    let source = lane.points();
    if source.is_empty() {
        return Ok(MixerAutomationLane::default());
    }
    let prefix_end = source.partition_point(|point| point.beat < start);
    let suffix_start = source.partition_point(|point| point.beat <= end);
    let has_prefix = prefix_end > 0;
    let has_suffix = suffix_start < source.len()
        || source
            .get(prefix_end..suffix_start)
            .is_some_and(|mid| mid.iter().any(|point| point.beat == end));

    if !has_prefix && !has_suffix {
        return Ok(MixerAutomationLane::default());
    }

    let mut points = Vec::new();
    points
        .try_reserve(prefix_end + (source.len() - suffix_start) + 3)
        .map_err(|_| Invalid("could not reserve cleared mixer points"))?;
    points.extend_from_slice(&source[..prefix_end]);

    if has_prefix && has_suffix {
        let (left_val, _) = mixer_sample(source, start, true)
            .ok_or(Invalid("missing mixer clear left boundary"))?;
        points.push(MixerAutomationPoint {
            beat: start,
            value: left_val,
            outgoing: AutomationInterpolation::Step,
        });
        let (right_val, right_out) = mixer_sample(source, end, false)
            .ok_or(Invalid("missing mixer clear right boundary"))?;
        points.push(MixerAutomationPoint {
            beat: end,
            value: right_val,
            outgoing: right_out,
        });
    } else if has_prefix {
        let (left_val, _) = mixer_sample(source, start, true)
            .ok_or(Invalid("missing mixer clear left boundary"))?;
        if points.last().is_some_and(|last| {
            last.outgoing != AutomationInterpolation::Step || last.value != left_val
        }) {
            points.push(MixerAutomationPoint {
                beat: start,
                value: left_val,
                outgoing: AutomationInterpolation::Step,
            });
        }
    } else {
        let (right_val, right_out) = mixer_sample(source, end, false)
            .ok_or(Invalid("missing mixer clear right boundary"))?;
        if start > BeatTime::ZERO && source[0].value.to_bits() != right_val.to_bits() {
            points.push(MixerAutomationPoint {
                beat: BeatTime::ZERO,
                value: source[0].value,
                outgoing: AutomationInterpolation::Step,
            });
        }
        points.push(MixerAutomationPoint {
            beat: end,
            value: right_val,
            outgoing: right_out,
        });
    }

    points.extend_from_slice(&source[suffix_start..]);
    MixerAutomationLane::new(target, points)
}

pub(super) fn overwrite_mixer_lane(
    lane: &MixerAutomationLane,
    target: MixerLaneTarget,
    fallback: f32,
    captured: Option<&CapturedMixerLane>,
    src_len_raw: u64,
    dst_start: BeatTime,
    dst_end: BeatTime,
) -> Result<MixerAutomationLane, Invalid> {
    let Some(cp) = captured else {
        return clear_mixer_lane(lane, target, dst_start, dst_end);
    };
    let dst_len_raw = dst_end.raw() - dst_start.raw();
    let existing = lane.points();
    let mut points = Vec::new();
    points
        .try_reserve(existing.len() + cp.interior.len() + 6)
        .map_err(|_| Invalid("could not reserve overwritten mixer points"))?;

    if existing.is_empty() {
        if dst_start > BeatTime::ZERO && fallback.to_bits() != cp.start_value.to_bits() {
            points.push(MixerAutomationPoint {
                beat: BeatTime::ZERO,
                value: fallback,
                outgoing: AutomationInterpolation::Step,
            });
        }
        points.push(MixerAutomationPoint {
            beat: dst_start,
            value: cp.start_value,
            outgoing: cp.start_outgoing,
        });
    } else {
        let prefix_end = existing.partition_point(|point| point.beat < dst_start);
        points.extend_from_slice(&existing[..prefix_end]);
        if prefix_end == 0
            && dst_start > BeatTime::ZERO
            && existing[0].value.to_bits() != cp.start_value.to_bits()
        {
            points.push(MixerAutomationPoint {
                beat: BeatTime::ZERO,
                value: existing[0].value,
                outgoing: AutomationInterpolation::Step,
            });
        }
        let left_val = if prefix_end > 0 {
            mixer_sample(existing, dst_start, true)
                .ok_or(Invalid("missing mixer overwrite left boundary"))?
                .0
        } else {
            existing[0].value
        };
        push_mixer_seam(
            &mut points,
            dst_start,
            left_val,
            cp.start_value,
            cp.start_outgoing,
        );
    }

    for point in &cp.interior {
        let mapped = map_relative_beat(point.beat.raw(), src_len_raw, dst_start, dst_len_raw)?;
        if mapped <= dst_start || mapped >= dst_end {
            continue;
        }
        if let Some(last) = points.last_mut()
            && last.beat == mapped
        {
            last.value = point.value;
            last.outgoing = point.outgoing;
        } else {
            points.push(MixerAutomationPoint {
                beat: mapped,
                ..*point
            });
        }
    }

    if existing.is_empty() {
        let needs_close = cp.end_incoming.to_bits() != fallback.to_bits()
            || points
                .last()
                .is_some_and(|last| last.outgoing != AutomationInterpolation::Step);
        if needs_close {
            push_mixer_seam(
                &mut points,
                dst_end,
                cp.end_incoming,
                fallback,
                AutomationInterpolation::Step,
            );
        }
    } else {
        let suffix_start = existing.partition_point(|point| point.beat <= dst_end);
        let (right_val, right_out) = mixer_sample(existing, dst_end, false)
            .ok_or(Invalid("missing mixer overwrite right boundary"))?;
        push_mixer_seam(&mut points, dst_end, cp.end_incoming, right_val, right_out);
        points.extend_from_slice(&existing[suffix_start..]);
    }

    if points.len() > MAX_MIXER_AUTOMATION_POINTS_PER_LANE {
        return Err(Invalid("mixer automation lane point limit reached"));
    }
    validate_mixer_points(target, &points)?;
    Ok(MixerAutomationLane { points })
}

pub(super) fn overwrite_send_lanes(
    track: &mut crate::Track,
    valid_returns: &BTreeSet<ReturnId>,
    captured_sends: &[(ReturnId, CapturedMixerLane)],
    src_len_raw: u64,
    dst_start: BeatTime,
    dst_end: BeatTime,
) -> Result<(), Invalid> {
    let mut return_ids = BTreeSet::<ReturnId>::new();
    for (ret, _) in &track.send_lanes {
        return_ids.insert(*ret);
    }
    for (ret, _) in captured_sends {
        if valid_returns.contains(ret) {
            return_ids.insert(*ret);
        }
    }
    if return_ids.is_empty() {
        return Ok(());
    }
    let mut next_sends = Vec::new();
    for ret in return_ids {
        let existing = track
            .send_lanes
            .iter()
            .find(|(id, _)| *id == ret)
            .map(|(_, lane)| lane);
        let captured = captured_sends
            .iter()
            .find(|(id, _)| *id == ret)
            .map(|(_, lane)| lane);
        let fallback = track
            .sends
            .iter()
            .find(|send| send.return_track() == ret)
            .map_or(0.0, |send| send.gain());
        let empty = MixerAutomationLane::default();
        let updated = overwrite_mixer_lane(
            existing.unwrap_or(&empty),
            MixerLaneTarget::Send(ret),
            fallback,
            captured,
            src_len_raw,
            dst_start,
            dst_end,
        )?;
        if !updated.is_empty() {
            next_sends
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve send automation"))?;
            next_sends.push((ret, updated));
        }
    }
    track.send_lanes = next_sends;
    Ok(())
}

pub(super) fn insert_gap_mixer_lane(
    lane: &MixerAutomationLane,
    target: MixerLaneTarget,
    at_beat: BeatTime,
    gap_raw: u64,
) -> Result<MixerAutomationLane, Invalid> {
    let source = lane.points();
    if source.is_empty() {
        return Ok(MixerAutomationLane::default());
    }
    let end_beat = BeatTime::from_raw(
        at_beat
            .raw()
            .checked_add(gap_raw)
            .ok_or(Invalid("mixer gap end overflow"))?,
    );
    let split = source.partition_point(|point| point.beat < at_beat);
    let mut points = Vec::new();
    points
        .try_reserve(source.len() + 2)
        .map_err(|_| Invalid("could not reserve shifted mixer points"))?;
    points.extend_from_slice(&source[..split]);

    let crosses = split > 0
        && split < source.len()
        && source[split - 1].outgoing != AutomationInterpolation::Step;
    if crosses {
        let (left_val, _) =
            mixer_sample(source, at_beat, true).ok_or(Invalid("missing mixer gap boundary"))?;
        points.push(MixerAutomationPoint {
            beat: at_beat,
            value: left_val,
            outgoing: AutomationInterpolation::Step,
        });
        if source[split].beat > at_beat {
            let (right_val, right_out) = mixer_sample(source, at_beat, false)
                .ok_or(Invalid("missing mixer gap right boundary"))?;
            points.push(MixerAutomationPoint {
                beat: end_beat,
                value: right_val,
                outgoing: right_out,
            });
        }
    }

    for point in &source[split..] {
        let shifted = BeatTime::from_raw(
            point
                .beat
                .raw()
                .checked_add(gap_raw)
                .ok_or(Invalid("shifted mixer point overflow"))?,
        );
        points.push(MixerAutomationPoint {
            beat: shifted,
            ..*point
        });
    }
    MixerAutomationLane::new(target, points)
}

// ---------------------------------------------------------------------------
// 3 & 4. DeviceAutomation transforms (owned devices + NativeSource devices)
// ---------------------------------------------------------------------------
