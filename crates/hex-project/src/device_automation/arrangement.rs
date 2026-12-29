//! Reassemble canonical device automation from consecutive half-open source
//! slices laid out in destination order. Section copies may repeat a source
//! slice. A two-point seam gives each adjacent curve its original limit without
//! inventing a one-tick ramp. Touch overlays retain their separately held values.
use super::{
    AutomationInterpolation, AutomationPoint, AutomationReadSelection, AutomationValue,
    DeviceAutomation, DeviceAutomationTarget, DeviceAutomationTouchSpan,
    MAX_DEVICE_AUTOMATION_LANES, MAX_DEVICE_AUTOMATION_POINTS_PER_LANE,
    MAX_DEVICE_AUTOMATION_TOUCH_SPANS, base_sample, touch,
};
use crate::{BeatTime, Device, DeviceId, Invalid, Project};
use std::collections::{BTreeMap, BTreeSet};

/// Shared source devices require rebinding and are edited separately.
fn direct_devices_mut(project: &mut Project) -> impl Iterator<Item = &mut Device> {
    project
        .tracks
        .iter_mut()
        .flat_map(crate::Track::owned_devices_mut)
        .chain(
            project
                .returns
                .iter_mut()
                .flat_map(|track| track.devices.iter_mut()),
        )
        .chain(project.main_devices.iter_mut())
}

/// A device's own lanes, or those of a track inside its group.
type LaneOwner = (Option<crate::TrackId>, DeviceId);

fn tracks_in_groups_mut(project: &mut Project) -> impl Iterator<Item = &mut crate::Track> {
    project
        .tracks
        .iter_mut()
        .filter(|track| !track.group_device_automation.is_empty())
}

struct Placement {
    start: BeatTime,
    end: Option<BeatTime>,
    destination: BeatTime,
}

impl Placement {
    fn map(&self, beat: BeatTime) -> Result<BeatTime, Invalid> {
        beat.raw()
            .checked_sub(self.start.raw())
            .and_then(|delta| self.destination.raw().checked_add(delta))
            .map(BeatTime::from_raw)
            .ok_or(Invalid("device automation section placement overflow"))
    }
}

/// Insert the source envelope interval together with the song-wide section
/// copy. Shift the original timeline after the insertion by the copy's length.
pub(crate) fn copy_section(
    project: &mut Project,
    start: BeatTime,
    end: BeatTime,
    insertion: BeatTime,
) -> Result<(), Invalid> {
    assemble(
        project,
        &[
            (BeatTime::ZERO, Some(insertion)),
            (start, Some(end)),
            (insertion, None),
        ],
    )
}

/// Cut the half-open section interval and ripple the surviving envelopes.
pub(crate) fn delete_section(
    project: &mut Project,
    start: BeatTime,
    end: BeatTime,
) -> Result<(), Invalid> {
    assemble(project, &[(BeatTime::ZERO, Some(start)), (end, None)])
}

/// Moving a section in either direction exchanges the two intervals between
/// the three sorted cuts. The prefix and suffix stay at their original beats.
pub(crate) fn reorder_section(
    project: &mut Project,
    [a, b, c]: [BeatTime; 3],
) -> Result<(), Invalid> {
    assemble(
        project,
        &[
            (BeatTime::ZERO, Some(a)),
            (b, Some(c)),
            (a, Some(b)),
            (c, None),
        ],
    )
}

fn assemble(project: &mut Project, slices: &[(BeatTime, Option<BeatTime>)]) -> Result<(), Invalid> {
    if !project.has_device_automation() && !project.has_group_device_automation() {
        return Ok(());
    }
    let mut next = BeatTime::ZERO;
    let mut placements = Vec::with_capacity(slices.len());
    for &(start, end) in slices {
        if end == Some(start) {
            continue;
        }
        let placement = Placement {
            start,
            end,
            destination: next,
        };
        if let Some(end) = end {
            next = placement.map(end)?;
        }
        placements.push(placement);
    }

    let edit = |lanes: &mut Vec<DeviceAutomation>| -> Result<(), Invalid> {
        for lane in lanes.iter_mut() {
            assemble_lane(lane, &placements)?;
        }
        // Deleting an entire touch-only envelope leaves no lane to read.
        lanes.retain(|lane| !lane.points.is_empty() || !lane.touch.is_empty());
        Ok(())
    };
    for device in direct_devices_mut(project) {
        edit(&mut device.automation)?;
    }
    for track in tracks_in_groups_mut(project) {
        for entry in &mut track.group_device_automation {
            edit(&mut entry.lanes)?;
        }
        track.prune_group_device_automation();
    }
    project.edit_automated_source_devices(|device| edit(&mut device.automation))?;
    project.validate_device_automation()
}

fn assemble_lane(lane: &mut DeviceAutomation, placements: &[Placement]) -> Result<(), Invalid> {
    if !lane.points.is_empty() {
        lane.points = assemble_points(lane.target, &lane.points, placements)?;
    }
    if !lane.touch.is_empty() {
        lane.touch = assemble_touches(&lane.touch, placements)?;
    }
    Ok(())
}

fn assemble_points(
    target: DeviceAutomationTarget,
    source: &[AutomationPoint],
    placements: &[Placement],
) -> Result<Vec<AutomationPoint>, Invalid> {
    let mut points = Vec::<AutomationPoint>::with_capacity(source.len());
    let mut previous_end = None;
    for placement in placements {
        let (value, outgoing) = base_sample(target, source, placement.start, false)
            .ok_or(Invalid("missing device automation section boundary"))?;
        let outgoing = outgoing.for_section(source, placement.start, placement.end, |p| p.beat);
        if let Some(end) = previous_end
            && points
                .last()
                .is_some_and(|point| point.outgoing != AutomationInterpolation::Step)
        {
            let (incoming, _) = base_sample(target, source, end, true).ok_or(Invalid(
                "missing incoming device automation section boundary",
            ))?;
            if incoming != value {
                points.push(AutomationPoint {
                    beat: placement.destination,
                    value: incoming,
                    outgoing: AutomationInterpolation::Step,
                });
            }
        }
        let first = source.partition_point(|point| point.beat <= placement.start);
        let authored = first > 0 && source[first - 1].beat == placement.start;
        if authored
            || outgoing != AutomationInterpolation::Step
            || points.last().is_none_or(|point| {
                point.outgoing != AutomationInterpolation::Step || point.value != value
            })
        {
            points.push(AutomationPoint {
                beat: placement.destination,
                value,
                outgoing,
            });
        }
        let last = placement.end.map_or(source.len(), |end| {
            source.partition_point(|point| point.beat < end)
        });
        for point in &source[first..last] {
            points.push(AutomationPoint {
                beat: placement.map(point.beat)?,
                outgoing: point
                    .outgoing
                    .for_section(source, point.beat, placement.end, |p| p.beat),
                ..*point
            });
        }
        previous_end = placement.end;
    }
    // The curve holds its first value backwards. An initial synthetic hold
    // that repeats that value spends capacity without changing the envelope.
    let first_start = placements.first().map(|placement| placement.start);
    if let [first, second, ..] = points.as_slice()
        && first_start.is_some_and(|start| !source.iter().any(|point| point.beat == start))
        && first.outgoing == AutomationInterpolation::Step
        && first.value == second.value
    {
        points.remove(0);
    }
    if points.len() > MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
        return Err(Invalid(
            "device automation section edit exceeds the lane point limit",
        ));
    }
    Ok(points)
}

fn assemble_touches(
    source: &[DeviceAutomationTouchSpan],
    placements: &[Placement],
) -> Result<Vec<DeviceAutomationTouchSpan>, Invalid> {
    let mut spans = Vec::with_capacity(source.len());
    for placement in placements {
        for span in source {
            let start = span.start.max(placement.start);
            let end = placement.end.map_or(span.end, |end| span.end.min(end));
            if start >= end {
                continue;
            }
            if spans.len() == MAX_DEVICE_AUTOMATION_TOUCH_SPANS {
                return Err(Invalid(
                    "device automation section edit exceeds the touch span limit",
                ));
            }
            let mut fragment = span.fragment(start, end)?;
            fragment.start = placement.map(start)?;
            fragment.end = placement.map(end)?;
            for step in &mut fragment.steps {
                step.beat = placement.map(step.beat)?;
            }
            spans.push(fragment);
        }
    }
    touch::validate(&spans)?;
    Ok(spans)
}

#[derive(Clone, Debug)]
struct CapturedPoints {
    start_value: AutomationValue,
    start_outgoing: AutomationInterpolation,
    start_authored: bool,
    end_incoming: AutomationValue,
    interior: Vec<AutomationPoint>,
}

#[derive(Clone, Debug)]
struct CapturedLane {
    read_selection: AutomationReadSelection,
    target: DeviceAutomationTarget,
    vst3_class: Option<[u8; 16]>,
    points: Option<CapturedPoints>,
    touch: Vec<DeviceAutomationTouchSpan>,
}

/// Finite device-automation slice captured from a single song section, rebased
/// to `[0, length)` and keyed by stable `DeviceId`.
#[derive(Clone, Debug, Default)]
pub(crate) struct CapturedDeviceAutomation {
    devices: BTreeMap<LaneOwner, Vec<CapturedLane>>,
}

impl CapturedDeviceAutomation {
    pub(crate) fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }
}

pub(crate) fn capture_section(
    project: &Project,
    start: BeatTime,
    end: BeatTime,
) -> Result<CapturedDeviceAutomation, Invalid> {
    if start >= end {
        return Err(Invalid(
            "device automation section capture requires a positive range",
        ));
    }
    let mut devices = BTreeMap::new();
    let mut capture_device = |owner: LaneOwner, automation: &[DeviceAutomation]| {
        if automation.is_empty() {
            return Ok(());
        }
        let mut lanes = Vec::new();
        for lane in automation {
            let points = if lane.points.is_empty() {
                None
            } else {
                let (start_value, start_outgoing) =
                    base_sample(lane.target, &lane.points, start, false)
                        .ok_or(Invalid("missing device automation capture start"))?;
                let start_outgoing =
                    start_outgoing.for_section(&lane.points, start, Some(end), |p| p.beat);
                let (end_incoming, _) = base_sample(lane.target, &lane.points, end, true)
                    .ok_or(Invalid("missing device automation capture end"))?;
                let start_authored = lane.points.iter().any(|point| point.beat == start);
                let first = lane.points.partition_point(|point| point.beat <= start);
                let last = lane.points.partition_point(|point| point.beat < end);
                let mut interior = Vec::new();
                interior
                    .try_reserve_exact(last.saturating_sub(first))
                    .map_err(|_| Invalid("could not reserve device automation section capture"))?;
                for point in &lane.points[first..last] {
                    interior.push(AutomationPoint {
                        outgoing: point.outgoing.for_section(
                            &lane.points,
                            point.beat,
                            Some(end),
                            |p| p.beat,
                        ),
                        beat: BeatTime::from_raw(
                            point
                                .beat
                                .raw()
                                .checked_sub(start.raw())
                                .ok_or(Invalid("device automation capture underflow"))?,
                        ),
                        ..*point
                    });
                }
                Some(CapturedPoints {
                    start_value,
                    start_outgoing,
                    start_authored,
                    end_incoming,
                    interior,
                })
            };
            let mut touch_spans = Vec::new();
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
                            .ok_or(Invalid("device automation touch capture underflow"))?,
                    );
                }
                touch_spans
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve device automation touch capture"))?;
                touch_spans.push(fragment);
            }
            if points.is_some() || !touch_spans.is_empty() {
                lanes
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve captured device automation lane"))?;
                lanes.push(CapturedLane {
                    read_selection: lane.read_selection,
                    target: lane.target,
                    vst3_class: lane.vst3_class,
                    points,
                    touch: touch_spans,
                });
            }
        }
        if !lanes.is_empty() {
            devices.insert(owner, lanes);
        }
        Ok::<_, Invalid>(())
    };
    for device in project.automation_devices() {
        capture_device((None, device.id()), device.automation())?;
    }
    for track in project.tracks() {
        for entry in track.group_device_automation() {
            capture_device((Some(track.id()), entry.device), &entry.lanes)?;
        }
    }
    Ok(CapturedDeviceAutomation { devices })
}

pub(crate) fn paste_section(
    project: &mut Project,
    at: BeatTime,
    length: BeatTime,
    captured: &CapturedDeviceAutomation,
) -> Result<(), Invalid> {
    if !project.has_device_automation()
        && !project.has_group_device_automation()
        && captured.is_empty()
    {
        return Ok(());
    }
    let end = BeatTime::from_raw(
        at.raw()
            .checked_add(length.raw())
            .ok_or(Invalid("device automation section paste overflow"))?,
    );
    let captured_ids: BTreeSet<DeviceId> = captured
        .devices
        .keys()
        .filter(|(track, _)| track.is_none())
        .map(|(_, device)| *device)
        .collect();
    let edit = |owner: LaneOwner, automation: &mut Vec<DeviceAutomation>| -> Result<(), Invalid> {
        let device_captured = captured.devices.get(&owner);
        let mut matched = vec![false; device_captured.map_or(0, Vec::len)];
        for lane in automation.iter_mut() {
            let captured_lane = device_captured.and_then(|lanes| {
                lanes
                    .iter()
                    .enumerate()
                    .find(|(_, item)| {
                        item.target == lane.target && item.vst3_class == lane.vst3_class
                    })
                    .map(|(index, item)| {
                        matched[index] = true;
                        item
                    })
            });
            if !lane.points.is_empty() || captured_lane.is_some_and(|item| item.points.is_some()) {
                lane.points = splice_pasted_points(
                    lane.target,
                    &lane.points,
                    at,
                    end,
                    length,
                    captured_lane.and_then(|item| item.points.as_ref()),
                )?;
            }
            if !lane.touch.is_empty() || captured_lane.is_some_and(|item| !item.touch.is_empty()) {
                lane.touch = splice_pasted_touches(
                    &lane.touch,
                    at,
                    length,
                    captured_lane.map_or(&[], |item| item.touch.as_slice()),
                )?;
            }
        }
        if let Some(lanes) = device_captured {
            for (index, item) in lanes.iter().enumerate() {
                if matched[index] {
                    continue;
                }
                if automation.len() >= MAX_DEVICE_AUTOMATION_LANES {
                    return Err(Invalid("device automation lane limit reached"));
                }
                let points = match &item.points {
                    Some(cp) => splice_pasted_points(item.target, &[], at, end, length, Some(cp))?,
                    None => Vec::new(),
                };
                let touch = if item.touch.is_empty() {
                    Vec::new()
                } else {
                    splice_pasted_touches(&[], at, length, &item.touch)?
                };
                if !points.is_empty() || !touch.is_empty() {
                    automation.push(DeviceAutomation {
                        read_selection: item.read_selection,
                        target: item.target,
                        vst3_class: item.vst3_class,
                        points,
                        touch,
                    });
                }
            }
        }
        automation.sort_by_key(|lane| lane.target);
        automation.retain(|lane| !lane.points.is_empty() || !lane.touch.is_empty());
        Ok(())
    };
    for device in direct_devices_mut(project) {
        edit((None, device.id), &mut device.automation)?;
    }
    for (track, device) in captured.devices.keys() {
        // A track that was removed, or no longer plays the group, has nothing to paste to.
        if let Some(track) = track
            && project.automates_group_device(*track, *device)
        {
            project.track_mut(*track)?.group_device_entry(*device);
        }
    }
    for track in tracks_in_groups_mut(project) {
        let id = track.id;
        for entry in &mut track.group_device_automation {
            edit((Some(id), entry.device), &mut entry.lanes)?;
        }
        track.prune_group_device_automation();
    }
    project.edit_automated_or_captured_source_devices(&captured_ids, |device| {
        edit((None, device.id), &mut device.automation)
    })?;
    project.validate_device_automation()
}

fn splice_pasted_points(
    target: DeviceAutomationTarget,
    source: &[AutomationPoint],
    at: BeatTime,
    end: BeatTime,
    length: BeatTime,
    captured: Option<&CapturedPoints>,
) -> Result<Vec<AutomationPoint>, Invalid> {
    let mut points = Vec::new();
    let reserve_len = source
        .len()
        .saturating_add(captured.map_or(2, |cp| cp.interior.len().saturating_add(4)));
    points
        .try_reserve(reserve_len)
        .map_err(|_| Invalid("could not reserve device automation paste points"))?;

    // 1. Prefix [0, at) from existing lane.
    if !source.is_empty() && at > BeatTime::ZERO {
        let (start_val, start_out) = base_sample(target, source, BeatTime::ZERO, false)
            .ok_or(Invalid("missing device automation paste prefix start"))?;
        let first = source.partition_point(|point| point.beat <= BeatTime::ZERO);
        let authored = first > 0 && source[first - 1].beat == BeatTime::ZERO;
        if authored || start_out != AutomationInterpolation::Step || points.is_empty() {
            points.push(AutomationPoint {
                beat: BeatTime::ZERO,
                value: start_val,
                outgoing: start_out,
            });
        }
        let last = source.partition_point(|point| point.beat < at);
        points.extend_from_slice(&source[first..last]);
        if let Some(last) = points.last_mut() {
            last.outgoing = last
                .outgoing
                .for_section(source, last.beat, Some(at), |p| p.beat);
        }
    }

    // 2. Inserted slice [at, end).
    let inserted_end_incoming = if let Some(cp) = captured {
        if !source.is_empty()
            && at > BeatTime::ZERO
            && points
                .last()
                .is_some_and(|point| point.outgoing != AutomationInterpolation::Step)
        {
            let (incoming, _) = base_sample(target, source, at, true)
                .ok_or(Invalid("missing device automation prefix boundary"))?;
            if incoming != cp.start_value {
                points.push(AutomationPoint {
                    beat: at,
                    value: incoming,
                    outgoing: AutomationInterpolation::Step,
                });
            }
        }
        if cp.start_authored
            || cp.start_outgoing != AutomationInterpolation::Step
            || points.last().is_none_or(|point| {
                point.outgoing != AutomationInterpolation::Step || point.value != cp.start_value
            })
        {
            points.push(AutomationPoint {
                beat: at,
                value: cp.start_value,
                outgoing: cp.start_outgoing,
            });
        }
        for point in &cp.interior {
            let beat = BeatTime::from_raw(
                at.raw()
                    .checked_add(point.beat.raw())
                    .ok_or(Invalid("device automation paste interior overflow"))?,
            );
            points.push(AutomationPoint { beat, ..*point });
        }
        Some(cp.end_incoming)
    } else if !source.is_empty() {
        // Hold the prevailing value across the inserted interval.
        let (held, _) = base_sample(target, source, at, true)
            .ok_or(Invalid("missing device automation paste hold boundary"))?;
        if points.last().is_none_or(|point| {
            point.outgoing != AutomationInterpolation::Step || point.value != held
        }) {
            points.push(AutomationPoint {
                beat: at,
                value: held,
                outgoing: AutomationInterpolation::Step,
            });
        }
        Some(held)
    } else {
        None
    };

    // 3. Suffix [at, ∞) from existing lane, shifted to [end, ∞).
    if !source.is_empty() {
        let (suffix_val, suffix_out) = base_sample(target, source, at, false)
            .ok_or(Invalid("missing device automation paste suffix start"))?;
        let suffix_out = suffix_out.for_section(source, at, None, |p| p.beat);
        if let Some(incoming) = inserted_end_incoming
            && points
                .last()
                .is_some_and(|point| point.outgoing != AutomationInterpolation::Step)
            && incoming != suffix_val
        {
            points.push(AutomationPoint {
                beat: end,
                value: incoming,
                outgoing: AutomationInterpolation::Step,
            });
        }
        let first = source.partition_point(|point| point.beat <= at);
        let authored = first > 0 && source[first - 1].beat == at;
        if authored
            || suffix_out != AutomationInterpolation::Step
            || points.last().is_none_or(|point| {
                point.outgoing != AutomationInterpolation::Step || point.value != suffix_val
            })
        {
            points.push(AutomationPoint {
                beat: end,
                value: suffix_val,
                outgoing: suffix_out,
            });
        }
        for point in &source[first..] {
            let beat = BeatTime::from_raw(
                point
                    .beat
                    .raw()
                    .checked_add(length.raw())
                    .ok_or(Invalid("device automation paste suffix overflow"))?,
            );
            points.push(AutomationPoint { beat, ..*point });
        }
    } else if let Some(incoming) = inserted_end_incoming
        && points
            .last()
            .is_some_and(|point| point.outgoing != AutomationInterpolation::Step)
    {
        points.push(AutomationPoint {
            beat: end,
            value: incoming,
            outgoing: AutomationInterpolation::Step,
        });
    }

    // Same synthetic-initial-hold trim as assemble_points.
    if !source.is_empty()
        && at > BeatTime::ZERO
        && let [first, second, ..] = points.as_slice()
        && !source.iter().any(|point| point.beat == BeatTime::ZERO)
        && first.outgoing == AutomationInterpolation::Step
        && first.value == second.value
    {
        points.remove(0);
    }
    if points.len() > MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
        return Err(Invalid(
            "device automation section edit exceeds the lane point limit",
        ));
    }
    Ok(points)
}

fn splice_pasted_touches(
    source: &[DeviceAutomationTouchSpan],
    at: BeatTime,
    length: BeatTime,
    captured: &[DeviceAutomationTouchSpan],
) -> Result<Vec<DeviceAutomationTouchSpan>, Invalid> {
    let mut spans = Vec::new();
    let push_span = |spans: &mut Vec<DeviceAutomationTouchSpan>,
                     span: DeviceAutomationTouchSpan|
     -> Result<(), Invalid> {
        if spans.len() >= MAX_DEVICE_AUTOMATION_TOUCH_SPANS {
            return Err(Invalid(
                "device automation section edit exceeds the touch span limit",
            ));
        }
        spans
            .try_reserve(1)
            .map_err(|_| Invalid("could not reserve device automation touch paste"))?;
        spans.push(span);
        Ok(())
    };
    // 1. Prefix [0, at)
    for span in source {
        let a = span.start;
        let b = span.end.min(at);
        if a < b {
            push_span(&mut spans, span.fragment(a, b)?)?;
        }
    }
    // 2. Inserted [at, at + length)
    for span in captured {
        let mut shifted = span.clone();
        shifted.start = BeatTime::from_raw(
            at.raw()
                .checked_add(span.start.raw())
                .ok_or(Invalid("device automation touch paste overflow"))?,
        );
        shifted.end = BeatTime::from_raw(
            at.raw()
                .checked_add(span.end.raw())
                .ok_or(Invalid("device automation touch paste overflow"))?,
        );
        for step in &mut shifted.steps {
            step.beat = BeatTime::from_raw(
                at.raw()
                    .checked_add(step.beat.raw())
                    .ok_or(Invalid("device automation touch paste step overflow"))?,
            );
        }
        push_span(&mut spans, shifted)?;
    }
    // 3. Suffix [at, ∞) shifted by +length
    for span in source {
        let a = span.start.max(at);
        let b = span.end;
        if a < b {
            let mut shifted = span.fragment(a, b)?;
            shifted.start = BeatTime::from_raw(
                a.raw()
                    .checked_add(length.raw())
                    .ok_or(Invalid("device automation touch suffix overflow"))?,
            );
            shifted.end = BeatTime::from_raw(
                b.raw()
                    .checked_add(length.raw())
                    .ok_or(Invalid("device automation touch suffix overflow"))?,
            );
            for step in &mut shifted.steps {
                step.beat = BeatTime::from_raw(
                    step.beat
                        .raw()
                        .checked_add(length.raw())
                        .ok_or(Invalid("device automation touch suffix step overflow"))?,
                );
            }
            push_span(&mut spans, shifted)?;
        }
    }
    touch::validate(&spans)?;
    Ok(spans)
}

#[cfg(test)]
mod tests {
    use crate::{
        AutomationCommand, AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime,
        Command, Created, DeviceAutomationTarget, DeviceCommand, Editor, ElementColor, Project,
        SectionCommand, TrackCommand,
    };
    use hex_lattice_contract::{DeviceTypeId, NativeDeviceState, ParameterId};
    use std::sync::Arc;

    #[test]
    fn paste_section_sorts_restored_device_automation_lanes_by_target() {
        let q = |beats: u64| BeatTime::from_quarters(beats).unwrap();
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "fx".into() }))
            .unwrap()
        else {
            panic!("track");
        };
        let state =
            NativeDeviceState::new(DeviceTypeId::from_static("hex.gain"), 1, vec![0; 4]).unwrap();
        let Created::Device(device) = editor
            .execute(Command::from(DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))
            .unwrap()
        else {
            panic!("device");
        };
        let Created::ArrangementSection(section_a) = editor
            .execute(Command::from(SectionCommand::AddArrangementSection {
                name: "a".into(),
                color: ElementColor::Amber,
                start: q(0),
                end: q(4),
            }))
            .unwrap()
        else {
            panic!("section a");
        };
        let p1 = ParameterId::from_static(1);
        let p2 = ParameterId::from_static(2);
        let t1 = DeviceAutomationTarget::Parameter(p1);
        let t2 = DeviceAutomationTarget::Parameter(p2);
        // Lane t1 exists only in [0, 4); lane t2 exists only in [4, 8).
        editor
            .execute(Command::from(AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: p1,
                points: vec![AutomationPoint {
                    beat: q(1),
                    value: AutomationValue::new(0.25).unwrap(),
                    outgoing: AutomationInterpolation::Linear,
                }],
            }))
            .unwrap();
        editor
            .execute(Command::from(AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: p2,
                points: vec![AutomationPoint {
                    beat: q(6),
                    value: AutomationValue::new(0.75).unwrap(),
                    outgoing: AutomationInterpolation::Linear,
                }],
            }))
            .unwrap();

        let clipboard = Arc::new(
            editor
                .project()
                .capture_arrangement_section(section_a)
                .unwrap(),
        );
        // Delete section [0, 4) and clear t1 completely while leaving t2 intact.
        editor
            .execute(Command::from(SectionCommand::DeleteArrangementSection(
                section_a,
            )))
            .unwrap();
        editor
            .execute(Command::from(AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: p1,
                points: Vec::new(),
            }))
            .unwrap();
        assert_eq!(
            editor
                .project()
                .device(device)
                .unwrap()
                .automation()
                .iter()
                .map(|l| l.target)
                .collect::<Vec<_>>(),
            vec![t2]
        );

        // Pasting the section back restores t1 < t2 and must sort device.automation.
        editor
            .execute(Command::from(SectionCommand::PasteArrangementSection {
                clipboard,
                at: q(0),
                gap_name: "gap".into(),
                gap_color: ElementColor::Rose,
            }))
            .unwrap();
        assert_eq!(
            editor
                .project()
                .device(device)
                .unwrap()
                .automation()
                .iter()
                .map(|l| l.target)
                .collect::<Vec<_>>(),
            vec![t1, t2]
        );
    }
}
