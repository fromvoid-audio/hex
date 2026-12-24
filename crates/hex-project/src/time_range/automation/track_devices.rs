//! Track-owned (and shared native-source) device automation capture, clear,
//! overwrite, prefix-slicing, and gap insertion.
use super::map_relative_beat;
use crate::device_automation::{
    AutomationInterpolation, AutomationPoint, AutomationReadSelection, AutomationValue,
    DeviceAutomation, DeviceAutomationTarget, DeviceAutomationTouchSpan,
    MAX_DEVICE_AUTOMATION_LANES, MAX_DEVICE_AUTOMATION_POINTS_PER_LANE,
    MAX_DEVICE_AUTOMATION_TOUCH_SPANS, base_sample, target_scale,
};
use crate::{BeatTime, Device, DeviceId, Invalid};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub(super) struct CapturedDeviceLane {
    pub(super) read_selection: AutomationReadSelection,
    pub(super) target: DeviceAutomationTarget,
    pub(super) vst3_class: Option<[u8; 16]>,
    pub(super) points: Option<CapturedDevicePoints>,
    pub(super) touch: Vec<DeviceAutomationTouchSpan>,
}

#[derive(Clone, Debug)]
pub(super) struct CapturedDevicePoints {
    pub(super) start_value: AutomationValue,
    pub(super) start_outgoing: AutomationInterpolation,
    pub(super) end_incoming: AutomationValue,
    pub(super) interior: Vec<AutomationPoint>,
}

pub(super) fn slice_captured_device_map(
    devices: &BTreeMap<DeviceId, Vec<CapturedDeviceLane>>,
    src_len_raw: u64,
    limit: BeatTime,
) -> Result<BTreeMap<DeviceId, Vec<CapturedDeviceLane>>, Invalid> {
    let mut sliced = BTreeMap::new();
    for (&device_id, lanes) in devices {
        let mut sliced_lanes = Vec::new();
        for lane in lanes {
            let points = lane
                .points
                .as_ref()
                .map(|cp| slice_captured_device_points(lane.target, cp, src_len_raw, limit))
                .transpose()?;
            let mut touch = Vec::new();
            for span in &lane.touch {
                let b = span.end.min(limit);
                if span.start < b {
                    touch
                        .try_reserve(1)
                        .map_err(|_| Invalid("could not reserve sliced device touch spans"))?;
                    touch.push(span.fragment(span.start, b)?);
                }
            }
            if points.is_some() || !touch.is_empty() {
                sliced_lanes
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve sliced device lanes"))?;
                sliced_lanes.push(CapturedDeviceLane {
                    read_selection: lane.read_selection,
                    target: lane.target,
                    vst3_class: lane.vst3_class,
                    points,
                    touch,
                });
            }
        }
        if !sliced_lanes.is_empty() {
            sliced.insert(device_id, sliced_lanes);
        }
    }
    Ok(sliced)
}

fn slice_captured_device_points(
    target: DeviceAutomationTarget,
    cp: &CapturedDevicePoints,
    src_len_raw: u64,
    limit: BeatTime,
) -> Result<CapturedDevicePoints, Invalid> {
    let split = cp.interior.partition_point(|point| point.beat < limit);
    let mut interior = Vec::new();
    interior
        .try_reserve_exact(split)
        .map_err(|_| Invalid("could not reserve sliced device automation"))?;
    interior.extend_from_slice(&cp.interior[..split]);
    let mut start_outgoing = cp.start_outgoing;
    let (left, value, outgoing) = match interior.last_mut() {
        Some(point) => (point.beat, point.value, &mut point.outgoing),
        None => (BeatTime::ZERO, cp.start_value, &mut start_outgoing),
    };
    let (right, incoming) = cp.interior.get(split).map_or(
        (BeatTime::from_raw(src_len_raw), cp.end_incoming),
        |point| (point.beat, point.value),
    );
    if limit <= left || limit > right {
        return Err(Invalid("invalid device automation slice boundary"));
    }
    let end_incoming = if target == DeviceAutomationTarget::HostBypass
        || *outgoing == AutomationInterpolation::Step
    {
        value
    } else if limit == right {
        incoming
    } else {
        let fraction = (limit.raw() - left.raw()) as f64 / (right.raw() - left.raw()) as f64;
        AutomationValue::new(outgoing.interpolate_on_scale(
            f64::from(value.get()),
            f64::from(incoming.get()),
            fraction,
            target_scale(target, hex_lattice_contract::AutomationScale::IDENTITY),
        ) as f32)?
    };
    *outgoing = outgoing.for_section(&[left, right], left, Some(limit), |beat| *beat);
    Ok(CapturedDevicePoints {
        start_value: cp.start_value,
        start_outgoing,
        end_incoming,
        interior,
    })
}

pub(super) fn capture_device_automation(
    device: &Device,
    start: BeatTime,
    end: BeatTime,
    out: &mut BTreeMap<DeviceId, Vec<CapturedDeviceLane>>,
) -> Result<(), Invalid> {
    if device.automation.is_empty() {
        return Ok(());
    }
    let mut lanes = Vec::new();
    for lane in &device.automation {
        let points = if lane.points.is_empty() {
            None
        } else {
            let (start_value, start_outgoing) =
                base_sample(lane.target, &lane.points, start, false)
                    .ok_or(Invalid("missing device automation capture start"))?;
            let (end_incoming, _) = base_sample(lane.target, &lane.points, end, true)
                .ok_or(Invalid("missing device automation capture end"))?;
            let first = lane.points.partition_point(|point| point.beat <= start);
            let last = lane.points.partition_point(|point| point.beat < end);
            let mut interior = Vec::new();
            interior
                .try_reserve_exact(last.saturating_sub(first))
                .map_err(|_| Invalid("could not reserve captured device automation"))?;
            for point in &lane.points[first..last] {
                interior.push(AutomationPoint {
                    beat: BeatTime::from_raw(
                        point
                            .beat
                            .raw()
                            .checked_sub(start.raw())
                            .ok_or(Invalid("captured device point underflow"))?,
                    ),
                    outgoing: point.outgoing.for_section(
                        &lane.points,
                        point.beat,
                        Some(end),
                        |p| p.beat,
                    ),
                    ..*point
                });
            }
            Some(CapturedDevicePoints {
                start_value,
                start_outgoing: start_outgoing
                    .for_section(&lane.points, start, Some(end), |p| p.beat),
                end_incoming,
                interior,
            })
        };

        let mut touch = Vec::new();
        for span in &lane.touch {
            let a = span.start.max(start);
            let b = span.end.min(end);
            if a >= b {
                continue;
            }
            let mut fragment = span.fragment(a, b)?;
            fragment.start = BeatTime::from_raw(a.raw() - start.raw());
            fragment.end = BeatTime::from_raw(b.raw() - start.raw());
            for step in &mut fragment.steps {
                step.beat = BeatTime::from_raw(
                    step.beat
                        .raw()
                        .checked_sub(start.raw())
                        .ok_or(Invalid("captured device touch underflow"))?,
                );
            }
            touch
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve captured device touch"))?;
            touch.push(fragment);
        }

        if points.is_some() || !touch.is_empty() {
            lanes
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve captured device lane"))?;
            lanes.push(CapturedDeviceLane {
                read_selection: lane.read_selection,
                target: lane.target,
                vst3_class: lane.vst3_class,
                points,
                touch,
            });
        }
    }
    if !lanes.is_empty() {
        out.insert(device.id(), lanes);
    }
    Ok(())
}

/// Push a device automation point while preserving the invariant of at most two
/// points at any single beat (incoming seam + outgoing seam).
fn push_device_point(points: &mut Vec<AutomationPoint>, next: AutomationPoint) {
    let same_beat_count = points
        .iter()
        .rev()
        .take_while(|point| point.beat == next.beat)
        .count();
    if same_beat_count >= 2 {
        if let Some(last) = points.last_mut() {
            *last = next;
        }
    } else if same_beat_count == 1
        && let Some(last) = points.last_mut()
        && last.value == next.value
    {
        last.outgoing = next.outgoing;
    } else {
        points.push(next);
    }
}

fn retain_prefix_curve(points: &mut [AutomationPoint], source: &[AutomationPoint], end: BeatTime) {
    if let Some(last) = points.last_mut() {
        last.outgoing = last
            .outgoing
            .for_section(source, last.beat, Some(end), |p| p.beat);
    }
}

fn clear_device_points(
    target: DeviceAutomationTarget,
    source: &[AutomationPoint],
    start: BeatTime,
    end: BeatTime,
) -> Result<Vec<AutomationPoint>, Invalid> {
    if source.is_empty() {
        return Ok(Vec::new());
    }
    let prefix_end = source.partition_point(|point| point.beat < start);
    let suffix_start = source.partition_point(|point| point.beat <= end);
    let has_prefix = prefix_end > 0;
    let has_suffix = suffix_start < source.len()
        || source
            .get(prefix_end..suffix_start)
            .is_some_and(|mid| mid.iter().any(|point| point.beat == end));

    if !has_prefix && !has_suffix {
        return Ok(Vec::new());
    }

    let mut points = Vec::new();
    points
        .try_reserve(prefix_end + (source.len() - suffix_start) + 3)
        .map_err(|_| Invalid("could not reserve cleared device automation points"))?;
    points.extend_from_slice(&source[..prefix_end]);
    retain_prefix_curve(&mut points, source, start);

    if has_prefix && has_suffix {
        let (left_val, _) = base_sample(target, source, start, true)
            .ok_or(Invalid("missing device clear left boundary"))?;
        push_device_point(
            &mut points,
            AutomationPoint {
                beat: start,
                value: left_val,
                outgoing: AutomationInterpolation::Step,
            },
        );
        let (right_val, right_out) = base_sample(target, source, end, false)
            .ok_or(Invalid("missing device clear right boundary"))?;
        push_device_point(
            &mut points,
            AutomationPoint {
                beat: end,
                value: right_val,
                outgoing: right_out.for_section(source, end, None, |p| p.beat),
            },
        );
    } else if has_prefix {
        let (left_val, _) = base_sample(target, source, start, true)
            .ok_or(Invalid("missing device clear left boundary"))?;
        if points.last().is_some_and(|last| {
            last.outgoing != AutomationInterpolation::Step || last.value != left_val
        }) {
            push_device_point(
                &mut points,
                AutomationPoint {
                    beat: start,
                    value: left_val,
                    outgoing: AutomationInterpolation::Step,
                },
            );
        }
    } else {
        let (right_val, right_out) = base_sample(target, source, end, false)
            .ok_or(Invalid("missing device clear right boundary"))?;
        if start > BeatTime::ZERO && source[0].value != right_val {
            push_device_point(
                &mut points,
                AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: source[0].value,
                    outgoing: AutomationInterpolation::Step,
                },
            );
        }
        push_device_point(
            &mut points,
            AutomationPoint {
                beat: end,
                value: right_val,
                outgoing: right_out.for_section(source, end, None, |p| p.beat),
            },
        );
    }

    points.extend_from_slice(&source[suffix_start..]);
    if points.len() > MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
        return Err(Invalid(
            "device automation envelope is empty or exceeds the project memory budget",
        ));
    }
    Ok(points)
}

fn clear_device_touch(
    spans: &[DeviceAutomationTouchSpan],
    start: BeatTime,
    end: BeatTime,
) -> Result<Vec<DeviceAutomationTouchSpan>, Invalid> {
    let mut kept = Vec::new();
    for span in spans {
        if span.end <= start || span.start >= end {
            kept.try_reserve(1)
                .map_err(|_| Invalid("could not reserve device touch spans"))?;
            kept.push(span.clone());
        } else {
            if span.start < start {
                kept.try_reserve(1)
                    .map_err(|_| Invalid("could not reserve device touch spans"))?;
                kept.push(span.fragment(span.start, start)?);
            }
            if span.end > end {
                kept.try_reserve(1)
                    .map_err(|_| Invalid("could not reserve device touch spans"))?;
                kept.push(span.fragment(end, span.end)?);
            }
        }
    }
    if kept.len() > MAX_DEVICE_AUTOMATION_TOUCH_SPANS {
        return Err(Invalid(
            "device automation touch spans overlap or exceed capacity",
        ));
    }
    Ok(kept)
}

pub(super) fn clear_device_automation(
    device: &mut Device,
    start: BeatTime,
    end: BeatTime,
) -> Result<(), Invalid> {
    if device.automation.is_empty() {
        return Ok(());
    }
    for lane in &mut device.automation {
        if !lane.points.is_empty() {
            lane.points = clear_device_points(lane.target, &lane.points, start, end)?;
        }
        if !lane.touch.is_empty() {
            lane.touch = clear_device_touch(&lane.touch, start, end)?;
        }
    }
    device
        .automation
        .retain(|lane| !lane.points.is_empty() || !lane.touch.is_empty());
    Ok(())
}

fn overwrite_device_points(
    target: DeviceAutomationTarget,
    existing: &[AutomationPoint],
    captured: Option<&CapturedDevicePoints>,
    src_len_raw: u64,
    dst_start: BeatTime,
    dst_end: BeatTime,
) -> Result<Vec<AutomationPoint>, Invalid> {
    let Some(cp) = captured else {
        return clear_device_points(target, existing, dst_start, dst_end);
    };
    let dst_len_raw = dst_end.raw() - dst_start.raw();
    let mut points = Vec::new();
    points
        .try_reserve(existing.len() + cp.interior.len() + 6)
        .map_err(|_| Invalid("could not reserve overwritten device automation points"))?;

    if !existing.is_empty() {
        let prefix_end = existing.partition_point(|point| point.beat < dst_start);
        points.extend_from_slice(&existing[..prefix_end]);
        retain_prefix_curve(&mut points, existing, dst_start);
        if prefix_end == 0 && dst_start > BeatTime::ZERO && existing[0].value != cp.start_value {
            push_device_point(
                &mut points,
                AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: existing[0].value,
                    outgoing: AutomationInterpolation::Step,
                },
            );
        } else if prefix_end > 0
            && points
                .last()
                .is_some_and(|last| last.outgoing != AutomationInterpolation::Step)
        {
            let (incoming, _) = base_sample(target, existing, dst_start, true)
                .ok_or(Invalid("missing device overwrite prefix boundary"))?;
            if incoming != cp.start_value {
                push_device_point(
                    &mut points,
                    AutomationPoint {
                        beat: dst_start,
                        value: incoming,
                        outgoing: AutomationInterpolation::Step,
                    },
                );
            }
        }
    }

    push_device_point(
        &mut points,
        AutomationPoint {
            beat: dst_start,
            value: cp.start_value,
            outgoing: cp.start_outgoing,
        },
    );

    for point in &cp.interior {
        let mapped = map_relative_beat(point.beat.raw(), src_len_raw, dst_start, dst_len_raw)?;
        if mapped <= dst_start || mapped >= dst_end {
            continue;
        }
        push_device_point(
            &mut points,
            AutomationPoint {
                beat: mapped,
                ..*point
            },
        );
    }

    if existing.is_empty() {
        if points
            .last()
            .is_some_and(|last| last.outgoing != AutomationInterpolation::Step)
        {
            push_device_point(
                &mut points,
                AutomationPoint {
                    beat: dst_end,
                    value: cp.end_incoming,
                    outgoing: AutomationInterpolation::Step,
                },
            );
        }
    } else {
        let suffix_start = existing.partition_point(|point| point.beat <= dst_end);
        let (right_val, right_out) = base_sample(target, existing, dst_end, false)
            .ok_or(Invalid("missing device overwrite suffix boundary"))?;
        if points
            .last()
            .is_some_and(|last| last.outgoing != AutomationInterpolation::Step)
            && cp.end_incoming != right_val
        {
            push_device_point(
                &mut points,
                AutomationPoint {
                    beat: dst_end,
                    value: cp.end_incoming,
                    outgoing: AutomationInterpolation::Step,
                },
            );
        }
        push_device_point(
            &mut points,
            AutomationPoint {
                beat: dst_end,
                value: right_val,
                outgoing: right_out.for_section(existing, dst_end, None, |p| p.beat),
            },
        );
        points.extend_from_slice(&existing[suffix_start..]);
    }

    if points.len() > MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
        return Err(Invalid(
            "device automation envelope is empty or exceeds the project memory budget",
        ));
    }
    Ok(points)
}

fn overwrite_device_touch(
    existing: &[DeviceAutomationTouchSpan],
    captured: &[DeviceAutomationTouchSpan],
    src_len_raw: u64,
    dst_start: BeatTime,
    dst_end: BeatTime,
) -> Result<Vec<DeviceAutomationTouchSpan>, Invalid> {
    let dst_len_raw = dst_end.raw() - dst_start.raw();
    let mut spans = clear_device_touch(existing, dst_start, dst_end)?;
    for span in captured {
        let start = map_relative_beat(span.start.raw(), src_len_raw, dst_start, dst_len_raw)?;
        let end = if span.end.raw() >= src_len_raw {
            dst_end
        } else {
            map_relative_beat(span.end.raw(), src_len_raw, dst_start, dst_len_raw)?.min(dst_end)
        };
        if start >= end {
            continue;
        }
        let mut steps: Vec<crate::DeviceAutomationTouchStep> = Vec::new();
        steps
            .try_reserve(span.steps.len())
            .map_err(|_| Invalid("could not reserve overwritten device touch steps"))?;
        for step in &span.steps {
            let beat = if step.beat == span.start {
                start
            } else {
                map_relative_beat(step.beat.raw(), src_len_raw, dst_start, dst_len_raw)?
            };
            if beat >= end {
                continue;
            }
            if let Some(last) = steps.last_mut()
                && last.beat == beat
            {
                last.value = step.value;
            } else {
                steps.push(crate::DeviceAutomationTouchStep {
                    beat,
                    value: step.value,
                });
            }
        }
        if steps.is_empty() {
            continue;
        }
        if spans.len() >= MAX_DEVICE_AUTOMATION_TOUCH_SPANS {
            return Err(Invalid(
                "device automation touch spans overlap or exceed capacity",
            ));
        }
        spans
            .try_reserve(1)
            .map_err(|_| Invalid("could not reserve device touch spans"))?;
        spans.push(DeviceAutomationTouchSpan { start, end, steps });
    }
    spans.sort_by_key(|span| span.start);
    Ok(spans)
}

pub(super) fn overwrite_device_automation(
    device: &mut Device,
    captured: Option<&Vec<CapturedDeviceLane>>,
    clear_unmatched: bool,
    src_len_raw: u64,
    dst_start: BeatTime,
    dst_end: BeatTime,
) -> Result<(), Invalid> {
    let Some(captured_lanes) = captured else {
        if clear_unmatched {
            clear_device_automation(device, dst_start, dst_end)?;
        }
        return Ok(());
    };
    let mut matched = vec![false; captured_lanes.len()];
    for lane in &mut device.automation {
        let matched_lane = captured_lanes
            .iter()
            .enumerate()
            .find(|(_, item)| item.target == lane.target && item.vst3_class == lane.vst3_class)
            .map(|(index, item)| {
                matched[index] = true;
                item
            });
        if !lane.points.is_empty() || matched_lane.is_some_and(|item| item.points.is_some()) {
            lane.points = overwrite_device_points(
                lane.target,
                &lane.points,
                matched_lane.and_then(|item| item.points.as_ref()),
                src_len_raw,
                dst_start,
                dst_end,
            )?;
        }
        if !lane.touch.is_empty() || matched_lane.is_some_and(|item| !item.touch.is_empty()) {
            lane.touch = overwrite_device_touch(
                &lane.touch,
                matched_lane.map_or(&[], |item| item.touch.as_slice()),
                src_len_raw,
                dst_start,
                dst_end,
            )?;
        }
    }
    for (index, item) in captured_lanes.iter().enumerate() {
        if matched[index] {
            continue;
        }
        if device.automation.len() >= MAX_DEVICE_AUTOMATION_LANES {
            return Err(Invalid("device automation lane limit reached"));
        }
        let points = match &item.points {
            Some(cp) => overwrite_device_points(
                item.target,
                &[],
                Some(cp),
                src_len_raw,
                dst_start,
                dst_end,
            )?,
            None => Vec::new(),
        };
        let touch = if item.touch.is_empty() {
            Vec::new()
        } else {
            overwrite_device_touch(&[], &item.touch, src_len_raw, dst_start, dst_end)?
        };
        if !points.is_empty() || !touch.is_empty() {
            device.automation.push(DeviceAutomation {
                read_selection: item.read_selection,
                target: item.target,
                vst3_class: item.vst3_class,
                points,
                touch,
            });
        }
    }
    device
        .automation
        .retain(|lane| !lane.points.is_empty() || !lane.touch.is_empty());
    device.automation.sort_by_key(|lane| lane.target);
    Ok(())
}

pub(super) fn insert_gap_device_automation(
    device: &mut Device,
    at_beat: BeatTime,
    gap_raw: u64,
) -> Result<(), Invalid> {
    if device.automation.is_empty() {
        return Ok(());
    }
    let end_beat = BeatTime::from_raw(
        at_beat
            .raw()
            .checked_add(gap_raw)
            .ok_or(Invalid("device automation gap overflow"))?,
    );
    for lane in &mut device.automation {
        if !lane.points.is_empty() {
            let source = &lane.points;
            let split = source.partition_point(|point| point.beat < at_beat);
            let mut points = Vec::new();
            points
                .try_reserve(source.len() + 2)
                .map_err(|_| Invalid("could not reserve shifted device automation points"))?;
            points.extend_from_slice(&source[..split]);
            retain_prefix_curve(&mut points, source, at_beat);

            let crosses = split > 0
                && split < source.len()
                && source[split - 1].outgoing != AutomationInterpolation::Step;
            if crosses {
                let (left_val, _) = base_sample(lane.target, source, at_beat, true)
                    .ok_or(Invalid("missing device gap boundary"))?;
                push_device_point(
                    &mut points,
                    AutomationPoint {
                        beat: at_beat,
                        value: left_val,
                        outgoing: AutomationInterpolation::Step,
                    },
                );
                if source[split].beat > at_beat {
                    let (right_val, right_out) =
                        base_sample(lane.target, source, at_beat, false)
                            .ok_or(Invalid("missing device gap right boundary"))?;
                    push_device_point(
                        &mut points,
                        AutomationPoint {
                            beat: end_beat,
                            value: right_val,
                            outgoing: right_out.for_section(source, at_beat, None, |p| p.beat),
                        },
                    );
                }
            }
            for point in &source[split..] {
                let shifted = BeatTime::from_raw(
                    point
                        .beat
                        .raw()
                        .checked_add(gap_raw)
                        .ok_or(Invalid("shifted device point overflow"))?,
                );
                push_device_point(
                    &mut points,
                    AutomationPoint {
                        beat: shifted,
                        ..*point
                    },
                );
            }
            if points.len() > MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
                return Err(Invalid(
                    "device automation envelope is empty or exceeds the project memory budget",
                ));
            }
            lane.points = points;
        }
        if !lane.touch.is_empty() {
            let mut spans = Vec::new();
            for span in &lane.touch {
                if span.end <= at_beat {
                    spans
                        .try_reserve(1)
                        .map_err(|_| Invalid("could not reserve shifted device touch"))?;
                    spans.push(span.clone());
                } else if span.start >= at_beat {
                    spans
                        .try_reserve(1)
                        .map_err(|_| Invalid("could not reserve shifted device touch"))?;
                    spans.push(shift_device_touch(span, gap_raw)?);
                } else {
                    if spans.len() + 2 > MAX_DEVICE_AUTOMATION_TOUCH_SPANS {
                        return Err(Invalid(
                            "device automation touch spans overlap or exceed capacity",
                        ));
                    }
                    spans
                        .try_reserve(2)
                        .map_err(|_| Invalid("could not reserve split device touch"))?;
                    spans.push(span.fragment(span.start, at_beat)?);
                    let right = span.fragment(at_beat, span.end)?;
                    spans.push(shift_device_touch(&right, gap_raw)?);
                }
            }
            lane.touch = spans;
        }
    }
    Ok(())
}

fn shift_device_touch(
    span: &DeviceAutomationTouchSpan,
    delta_raw: u64,
) -> Result<DeviceAutomationTouchSpan, Invalid> {
    let shift = |beat: BeatTime| {
        beat.raw()
            .checked_add(delta_raw)
            .map(BeatTime::from_raw)
            .ok_or(Invalid("shifted device touch overflow"))
    };
    let mut steps = Vec::new();
    steps
        .try_reserve_exact(span.steps.len())
        .map_err(|_| Invalid("could not reserve shifted device touch steps"))?;
    for step in &span.steps {
        steps.push(crate::DeviceAutomationTouchStep {
            beat: shift(step.beat)?,
            value: step.value,
        });
    }
    Ok(DeviceAutomationTouchSpan {
        start: shift(span.start)?,
        end: shift(span.end)?,
        steps,
    })
}
