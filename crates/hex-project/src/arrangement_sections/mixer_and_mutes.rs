//! Shared song-section transforms for track mixer automation lanes (`balance_lane`,
//! `mute_lane`, `send_lanes`) and group output mute frame ranges (`group_output_mutes`)
//! across reorder, splice, and section clipboard capture/paste pipelines.

use super::{BeatTime, Invalid, SectionReorderPreview};
use crate::{
    AutomationInterpolation, MixerAutomationLane, MixerAutomationPoint, MixerLaneTarget, ReturnId,
    Track,
};
use std::collections::BTreeSet;

pub(super) use super::group_mutes::{reorder_group_mutes, splice_group_mutes};

fn send_fallback(track: &Track, return_id: ReturnId) -> f32 {
    track
        .sends()
        .iter()
        .find(|send| send.return_track() == return_id)
        .map_or(0.0, crate::SendLevel::gain)
}

#[derive(Clone, Debug)]
pub(super) struct CapturedMixerLane {
    pub(super) start_value: f32,
    pub(super) start_outgoing: AutomationInterpolation,
    pub(super) end_incoming: f32,
    pub(super) points: Vec<MixerAutomationPoint>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct CapturedTrackMixerAndMutes {
    pub(super) balance: Option<CapturedMixerLane>,
    pub(super) mute: Option<CapturedMixerLane>,
    pub(super) sends: Vec<(ReturnId, CapturedMixerLane)>,
    pub(super) group_output_mutes: Vec<(u64, u64)>,
}

#[derive(Clone, Copy)]
struct MixerPlacement {
    start: BeatTime,
    end: Option<BeatTime>,
    destination: BeatTime,
}

fn sample_mixer(
    points: &[MixerAutomationPoint],
    fallback: f32,
    beat: BeatTime,
    left: bool,
) -> (f32, AutomationInterpolation) {
    if points.is_empty() {
        return (fallback, AutomationInterpolation::Step);
    }
    let next = points.partition_point(|p| p.beat < beat);
    if let Some(point) = points.get(next)
        && point.beat == beat
    {
        if !left {
            return (point.value, point.outgoing);
        }
        if next == 0 {
            return (point.value, AutomationInterpolation::Step);
        }
        let prior = points[next - 1];
        if prior.outgoing == AutomationInterpolation::Step {
            return (prior.value, AutomationInterpolation::Step);
        }
        return (point.value, prior.outgoing);
    }
    if next == 0 {
        return (points[0].value, AutomationInterpolation::Step);
    }
    let prior = points[next - 1];
    let Some(right) = points.get(next) else {
        return (prior.value, AutomationInterpolation::Step);
    };
    if prior.outgoing == AutomationInterpolation::Step {
        return (prior.value, AutomationInterpolation::Step);
    }
    let span = right.beat.raw().saturating_sub(prior.beat.raw());
    if span == 0 {
        return (prior.value, prior.outgoing);
    }
    let elapsed = beat.raw().saturating_sub(prior.beat.raw());
    let fraction = elapsed as f64 / span as f64;
    let value = prior
        .outgoing
        .interpolate(f64::from(prior.value), f64::from(right.value), fraction)
        as f32;
    (value, prior.outgoing)
}

fn push_mixer_point(points: &mut Vec<MixerAutomationPoint>, point: MixerAutomationPoint) {
    if let Some(last) = points.last_mut() {
        if last.beat == point.beat {
            *last = point;
            return;
        }
        if last.outgoing == AutomationInterpolation::Step
            && point.outgoing == AutomationInterpolation::Step
            && last.value == point.value
        {
            return;
        }
    }
    points.push(point);
}

fn assemble_mixer_lane(
    lane: &MixerAutomationLane,
    target: MixerLaneTarget,
    fallback: f32,
    placements: &[MixerPlacement],
) -> Result<MixerAutomationLane, Invalid> {
    if lane.is_empty() {
        return Ok(MixerAutomationLane::default());
    }
    let source = lane.points();
    let mut points = Vec::with_capacity(source.len().saturating_add(placements.len() * 2));
    for placement in placements {
        if let Some(end) = placement.end
            && placement.start >= end
        {
            continue;
        }
        let (value, outgoing) = sample_mixer(source, fallback, placement.start, false);
        push_mixer_point(
            &mut points,
            MixerAutomationPoint {
                beat: placement.destination,
                value,
                outgoing,
            },
        );
        let first = source.partition_point(|p| p.beat <= placement.start);
        let last = placement
            .end
            .map_or(source.len(), |end| source.partition_point(|p| p.beat < end));
        for point in &source[first..last] {
            let offset = point.beat.raw() - placement.start.raw();
            let beat = BeatTime::from_raw(
                placement
                    .destination
                    .raw()
                    .checked_add(offset)
                    .ok_or(Invalid("mixer automation section beat overflow"))?,
            );
            push_mixer_point(&mut points, MixerAutomationPoint { beat, ..*point });
        }
    }
    MixerAutomationLane::new(target, points)
}

fn reorder_placements(preview: &SectionReorderPreview) -> Result<Vec<MixerPlacement>, Invalid> {
    let len = preview.source_end.raw() - preview.source_start.raw();
    let mut placements = Vec::with_capacity(4);
    if preview.insertion_beat < preview.source_start {
        if preview.insertion_beat > BeatTime::ZERO {
            placements.push(MixerPlacement {
                start: BeatTime::ZERO,
                end: Some(preview.insertion_beat),
                destination: BeatTime::ZERO,
            });
        }
        placements.push(MixerPlacement {
            start: preview.source_start,
            end: Some(preview.source_end),
            destination: preview.insertion_beat,
        });
        let shifted_mid = BeatTime::from_raw(
            preview
                .insertion_beat
                .raw()
                .checked_add(len)
                .ok_or(Invalid("mixer automation reorder overflow"))?,
        );
        placements.push(MixerPlacement {
            start: preview.insertion_beat,
            end: Some(preview.source_start),
            destination: shifted_mid,
        });
        placements.push(MixerPlacement {
            start: preview.source_end,
            end: None,
            destination: preview.source_end,
        });
    } else {
        if preview.source_start > BeatTime::ZERO {
            placements.push(MixerPlacement {
                start: BeatTime::ZERO,
                end: Some(preview.source_start),
                destination: BeatTime::ZERO,
            });
        }
        placements.push(MixerPlacement {
            start: preview.source_end,
            end: Some(preview.insertion_beat),
            destination: preview.source_start,
        });
        let moved_dest = BeatTime::from_raw(
            preview
                .insertion_beat
                .raw()
                .checked_sub(len)
                .ok_or(Invalid("mixer automation reorder underflow"))?,
        );
        placements.push(MixerPlacement {
            start: preview.source_start,
            end: Some(preview.source_end),
            destination: moved_dest,
        });
        placements.push(MixerPlacement {
            start: preview.insertion_beat,
            end: None,
            destination: preview.insertion_beat,
        });
    }
    Ok(placements)
}

pub(super) fn transform_track_mixer_for_reorder(
    track: &mut Track,
    preview: &SectionReorderPreview,
) -> Result<(), Invalid> {
    let placements = reorder_placements(preview)?;
    track.balance_lane = assemble_mixer_lane(
        &track.balance_lane,
        MixerLaneTarget::Balance,
        track.balance,
        &placements,
    )?;
    track.mute_lane = assemble_mixer_lane(
        &track.mute_lane,
        MixerLaneTarget::Mute,
        if track.muted { 1.0 } else { 0.0 },
        &placements,
    )?;
    let mut new_sends = Vec::with_capacity(track.send_lanes.len());
    for &(return_id, ref lane) in &track.send_lanes {
        let fallback = send_fallback(track, return_id);
        let transformed = assemble_mixer_lane(
            lane,
            MixerLaneTarget::Send(return_id),
            fallback,
            &placements,
        )?;
        if !transformed.is_empty() {
            new_sends.push((return_id, transformed));
        }
    }
    track.send_lanes = new_sends;
    Ok(())
}

fn transform_mixer_lane_for_splice(
    lane: &MixerAutomationLane,
    target: MixerLaneTarget,
    fallback: f32,
    transform: super::splice::Transform,
) -> Result<MixerAutomationLane, Invalid> {
    if lane.is_empty() {
        return Ok(MixerAutomationLane::default());
    }
    match transform {
        super::splice::Transform::Insert { at, end, .. } => {
            let source = lane.points();
            let mut points = Vec::with_capacity(source.len().saturating_add(4));
            if at > BeatTime::ZERO {
                let first_cut = source.partition_point(|p| p.beat < at);
                points.extend_from_slice(&source[..first_cut]);
            }
            let (held, _) = sample_mixer(source, fallback, at, true);
            push_mixer_point(
                &mut points,
                MixerAutomationPoint {
                    beat: at,
                    value: held,
                    outgoing: AutomationInterpolation::Step,
                },
            );
            let (suffix_val, suffix_out) = sample_mixer(source, fallback, at, false);
            push_mixer_point(
                &mut points,
                MixerAutomationPoint {
                    beat: end,
                    value: suffix_val,
                    outgoing: suffix_out,
                },
            );
            let length = end.raw() - at.raw();
            let after = source.partition_point(|p| p.beat <= at);
            for point in &source[after..] {
                let beat = BeatTime::from_raw(
                    point
                        .beat
                        .raw()
                        .checked_add(length)
                        .ok_or(Invalid("mixer automation insert overflow"))?,
                );
                push_mixer_point(&mut points, MixerAutomationPoint { beat, ..*point });
            }
            MixerAutomationLane::new(target, points)
        }
        super::splice::Transform::Delete { start, end } => {
            let mut placements = Vec::with_capacity(2);
            if start > BeatTime::ZERO {
                placements.push(MixerPlacement {
                    start: BeatTime::ZERO,
                    end: Some(start),
                    destination: BeatTime::ZERO,
                });
            }
            placements.push(MixerPlacement {
                start: end,
                end: None,
                destination: start,
            });
            assemble_mixer_lane(lane, target, fallback, &placements)
        }
        super::splice::Transform::Duplicate { start, end } => {
            let length = end.raw() - start.raw();
            let shifted_end = BeatTime::from_raw(
                end.raw()
                    .checked_add(length)
                    .ok_or(Invalid("mixer automation duplicate overflow"))?,
            );
            let placements = [
                MixerPlacement {
                    start: BeatTime::ZERO,
                    end: Some(end),
                    destination: BeatTime::ZERO,
                },
                MixerPlacement {
                    start,
                    end: Some(end),
                    destination: end,
                },
                MixerPlacement {
                    start: end,
                    end: None,
                    destination: shifted_end,
                },
            ];
            assemble_mixer_lane(lane, target, fallback, &placements)
        }
    }
}

pub(super) fn transform_track_mixer_for_splice(
    track: &mut Track,
    transform: super::splice::Transform,
) -> Result<(), Invalid> {
    track.balance_lane = transform_mixer_lane_for_splice(
        &track.balance_lane,
        MixerLaneTarget::Balance,
        track.balance,
        transform,
    )?;
    track.mute_lane = transform_mixer_lane_for_splice(
        &track.mute_lane,
        MixerLaneTarget::Mute,
        if track.muted { 1.0 } else { 0.0 },
        transform,
    )?;
    let mut new_sends = Vec::with_capacity(track.send_lanes.len());
    for &(return_id, ref lane) in &track.send_lanes {
        let fallback = send_fallback(track, return_id);
        let transformed = transform_mixer_lane_for_splice(
            lane,
            MixerLaneTarget::Send(return_id),
            fallback,
            transform,
        )?;
        if !transformed.is_empty() {
            new_sends.push((return_id, transformed));
        }
    }
    track.send_lanes = new_sends;
    Ok(())
}

fn capture_mixer_lane(
    lane: &MixerAutomationLane,
    fallback: f32,
    start: BeatTime,
    end: BeatTime,
) -> Option<CapturedMixerLane> {
    if lane.is_empty() {
        return None;
    }
    let source = lane.points();
    let (start_value, start_outgoing) = sample_mixer(source, fallback, start, false);
    let (end_incoming, _) = sample_mixer(source, fallback, end, true);
    let mut points = Vec::new();
    for point in source {
        if start < point.beat && point.beat < end {
            points.push(MixerAutomationPoint {
                beat: BeatTime::from_raw(point.beat.raw() - start.raw()),
                ..*point
            });
        }
    }
    Some(CapturedMixerLane {
        start_value,
        start_outgoing,
        end_incoming,
        points,
    })
}

fn splice_captured_mixer_lane(
    lane: &MixerAutomationLane,
    target: MixerLaneTarget,
    fallback: f32,
    at: BeatTime,
    end: BeatTime,
    length: BeatTime,
    captured: Option<&CapturedMixerLane>,
) -> Result<MixerAutomationLane, Invalid> {
    if lane.is_empty() && captured.is_none() {
        return Ok(MixerAutomationLane::default());
    }
    let source = lane.points();
    let mut points = Vec::with_capacity(
        source
            .len()
            .saturating_add(captured.map_or(0, |c| c.points.len()))
            .saturating_add(6),
    );
    if !source.is_empty() && at > BeatTime::ZERO {
        let first_cut = source.partition_point(|p| p.beat < at);
        points.extend_from_slice(&source[..first_cut]);
    }
    if let Some(cp) = captured {
        push_mixer_point(
            &mut points,
            MixerAutomationPoint {
                beat: at,
                value: cp.start_value,
                outgoing: cp.start_outgoing,
            },
        );
        for point in &cp.points {
            let beat = BeatTime::from_raw(
                at.raw()
                    .checked_add(point.beat.raw())
                    .ok_or(Invalid("mixer automation paste interior overflow"))?,
            );
            push_mixer_point(&mut points, MixerAutomationPoint { beat, ..*point });
        }
        if source.is_empty()
            && (cp.start_outgoing != AutomationInterpolation::Step
                || cp
                    .points
                    .last()
                    .is_some_and(|p| p.outgoing != AutomationInterpolation::Step))
        {
            push_mixer_point(
                &mut points,
                MixerAutomationPoint {
                    beat: end,
                    value: cp.end_incoming,
                    outgoing: AutomationInterpolation::Step,
                },
            );
        }
    } else if !source.is_empty() {
        let (held, _) = sample_mixer(source, fallback, at, true);
        push_mixer_point(
            &mut points,
            MixerAutomationPoint {
                beat: at,
                value: held,
                outgoing: AutomationInterpolation::Step,
            },
        );
    }
    if !source.is_empty() {
        let (suffix_val, suffix_out) = sample_mixer(source, fallback, at, false);
        push_mixer_point(
            &mut points,
            MixerAutomationPoint {
                beat: end,
                value: suffix_val,
                outgoing: suffix_out,
            },
        );
        let after = source.partition_point(|p| p.beat <= at);
        for point in &source[after..] {
            let beat = BeatTime::from_raw(
                point
                    .beat
                    .raw()
                    .checked_add(length.raw())
                    .ok_or(Invalid("mixer automation paste suffix overflow"))?,
            );
            push_mixer_point(&mut points, MixerAutomationPoint { beat, ..*point });
        }
    }
    MixerAutomationLane::new(target, points)
}

pub(super) fn capture_track_mixer_and_mutes(
    track: &Track,
    start: BeatTime,
    end: BeatTime,
    start_frame: u64,
    end_frame: u64,
) -> CapturedTrackMixerAndMutes {
    let balance = capture_mixer_lane(&track.balance_lane, track.balance, start, end);
    let mute = capture_mixer_lane(
        &track.mute_lane,
        if track.muted { 1.0 } else { 0.0 },
        start,
        end,
    );
    let mut sends = Vec::new();
    for &(return_id, ref lane) in &track.send_lanes {
        if let Some(cap) = capture_mixer_lane(lane, send_fallback(track, return_id), start, end) {
            sends.push((return_id, cap));
        }
    }
    let group_output_mutes =
        super::group_mutes::capture_group_mutes(track.group_output_mutes(), start_frame, end_frame);
    CapturedTrackMixerAndMutes {
        balance,
        mute,
        sends,
        group_output_mutes,
    }
}

#[derive(Clone, Copy)]
pub(super) struct PasteWindow {
    pub(super) at: BeatTime,
    pub(super) end: BeatTime,
    pub(super) length: BeatTime,
    pub(super) start_frame: u64,
    pub(super) frame_length: u64,
}

pub(super) fn paste_track_mixer_and_mutes(
    track: &mut Track,
    window: PasteWindow,
    valid_returns: &BTreeSet<ReturnId>,
    captured: Option<&CapturedTrackMixerAndMutes>,
) -> Result<(), Invalid> {
    let PasteWindow {
        at,
        end,
        length,
        start_frame,
        frame_length,
    } = window;
    track.balance_lane = splice_captured_mixer_lane(
        &track.balance_lane,
        MixerLaneTarget::Balance,
        track.balance,
        at,
        end,
        length,
        captured.and_then(|c| c.balance.as_ref()),
    )?;
    track.mute_lane = splice_captured_mixer_lane(
        &track.mute_lane,
        MixerLaneTarget::Mute,
        if track.muted { 1.0 } else { 0.0 },
        at,
        end,
        length,
        captured.and_then(|c| c.mute.as_ref()),
    )?;

    let mut return_ids: BTreeSet<ReturnId> = track.send_lanes.iter().map(|&(id, _)| id).collect();
    if let Some(cap) = captured {
        for &(return_id, _) in &cap.sends {
            if valid_returns.contains(&return_id) {
                return_ids.insert(return_id);
            }
        }
    }
    let mut new_sends = Vec::with_capacity(return_ids.len());
    for return_id in return_ids {
        let existing = track.send_lane(return_id).cloned().unwrap_or_default();
        let cap_lane = captured
            .and_then(|c| c.sends.iter().find(|(id, _)| *id == return_id))
            .map(|(_, lane)| lane);
        let spliced = splice_captured_mixer_lane(
            &existing,
            MixerLaneTarget::Send(return_id),
            send_fallback(track, return_id),
            at,
            end,
            length,
            cap_lane,
        )?;
        if !spliced.is_empty() {
            new_sends.push((return_id, spliced));
        }
    }
    track.send_lanes = new_sends;

    if track.is_group() {
        track.group_output_mutes = super::group_mutes::paste_group_mutes(
            track.group_output_mutes(),
            start_frame,
            frame_length,
            captured.map_or(&[], |c| c.group_output_mutes.as_slice()),
        )?;
    }
    Ok(())
}

pub(super) fn track_mixer_point_count(track: &Track) -> Result<usize, Invalid> {
    let mut total = track
        .balance_lane
        .points()
        .len()
        .checked_add(track.mute_lane.points().len())
        .ok_or(Invalid("mixer automation point count overflow"))?;
    for (_, lane) in &track.send_lanes {
        total = total
            .checked_add(lane.points().len())
            .ok_or(Invalid("mixer automation point count overflow"))?;
    }
    Ok(total)
}
