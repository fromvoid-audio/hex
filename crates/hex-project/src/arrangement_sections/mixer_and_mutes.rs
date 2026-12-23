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
    push_mixer_point(
        points,
        MixerAutomationPoint {
            beat: seam,
            value: outgoing_val,
            outgoing: outgoing_mode,
        },
    );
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
    let mut points = Vec::with_capacity(source.len().saturating_add(placements.len() * 3));
    let mut prev_end_incoming: Option<f32> = None;
    for placement in placements {
        if let Some(end) = placement.end
            && placement.start >= end
        {
            continue;
        }
        let (value, outgoing) = sample_mixer(source, fallback, placement.start, false);
        let outgoing = outgoing.for_section(source, placement.start, placement.end, |p| p.beat);
        if let Some(incoming) = prev_end_incoming {
            push_mixer_seam(
                &mut points,
                placement.destination,
                incoming,
                value,
                outgoing,
            );
        } else {
            push_mixer_point(
                &mut points,
                MixerAutomationPoint {
                    beat: placement.destination,
                    value,
                    outgoing,
                },
            );
        }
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
            let outgoing = point
                .outgoing
                .for_section(source, point.beat, placement.end, |p| p.beat);
            push_mixer_point(
                &mut points,
                MixerAutomationPoint {
                    beat,
                    outgoing,
                    ..*point
                },
            );
        }
        prev_end_incoming = placement
            .end
            .map(|end| sample_mixer(source, fallback, end, true).0);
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
        super::splice::Transform::Insert { at, end, length } => splice_captured_mixer_lane(
            lane,
            target,
            fallback,
            at,
            end,
            BeatTime::from_raw(length),
            None,
        ),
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
    let start_outgoing = start_outgoing.for_section(source, start, Some(end), |p| p.beat);
    let (end_incoming, _) = sample_mixer(source, fallback, end, true);
    let mut points = Vec::new();
    for point in source {
        if start < point.beat && point.beat < end {
            points.push(MixerAutomationPoint {
                beat: BeatTime::from_raw(point.beat.raw() - start.raw()),
                outgoing: point
                    .outgoing
                    .for_section(source, point.beat, Some(end), |p| p.beat),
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
        if first_cut > 0 {
            points.extend_from_slice(&source[..first_cut]);
            if let Some(last) = points.last_mut() {
                last.outgoing = last
                    .outgoing
                    .for_section(source, last.beat, Some(at), |p| p.beat);
            }
        } else if let Some(cp) = captured
            && source[0].value.to_bits() != cp.start_value.to_bits()
        {
            push_mixer_point(
                &mut points,
                MixerAutomationPoint {
                    beat: BeatTime::ZERO,
                    value: source[0].value,
                    outgoing: AutomationInterpolation::Step,
                },
            );
        }
    }
    if let Some(cp) = captured {
        if !source.is_empty() {
            let (prefix_incoming, _) = sample_mixer(source, fallback, at, true);
            push_mixer_seam(
                &mut points,
                at,
                prefix_incoming,
                cp.start_value,
                cp.start_outgoing,
            );
        } else {
            if at > BeatTime::ZERO && fallback.to_bits() != cp.start_value.to_bits() {
                push_mixer_point(
                    &mut points,
                    MixerAutomationPoint {
                        beat: BeatTime::ZERO,
                        value: fallback,
                        outgoing: AutomationInterpolation::Step,
                    },
                );
            }
            push_mixer_point(
                &mut points,
                MixerAutomationPoint {
                    beat: at,
                    value: cp.start_value,
                    outgoing: cp.start_outgoing,
                },
            );
        }
        for point in &cp.points {
            let beat = BeatTime::from_raw(
                at.raw()
                    .checked_add(point.beat.raw())
                    .ok_or(Invalid("mixer automation paste interior overflow"))?,
            );
            push_mixer_point(&mut points, MixerAutomationPoint { beat, ..*point });
        }
        if source.is_empty() {
            let needs_close = cp.end_incoming.to_bits() != fallback.to_bits()
                || points
                    .last()
                    .is_some_and(|p| p.outgoing != AutomationInterpolation::Step);
            if needs_close {
                push_mixer_seam(
                    &mut points,
                    end,
                    cp.end_incoming,
                    fallback,
                    AutomationInterpolation::Step,
                );
            }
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
        let suffix_out = suffix_out.for_section(source, at, None, |p| p.beat);
        if let Some(cp) = captured {
            push_mixer_seam(&mut points, end, cp.end_incoming, suffix_val, suffix_out);
        } else {
            push_mixer_point(
                &mut points,
                MixerAutomationPoint {
                    beat: end,
                    value: suffix_val,
                    outgoing: suffix_out,
                },
            );
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arrangement_sections::splice::Transform;

    fn b(whole: u64) -> BeatTime {
        BeatTime::from_quarters(whole).unwrap()
    }

    fn assert_close(actual: Option<f32>, expected: f32, label: &str) {
        let v = actual.expect(label);
        assert!(
            (v - expected).abs() < 1e-3,
            "{label}: expected {expected}, got {v}"
        );
    }

    #[test]
    fn duplicate_section_preserves_linear_and_curve_mixer_ramps_across_seam() {
        // Linear balance ramp from -1.0 at beat 0 to +1.0 at beat 4.
        let linear = MixerAutomationLane::new(
            MixerLaneTarget::Balance,
            vec![
                MixerAutomationPoint {
                    beat: b(0),
                    value: -1.0,
                    outgoing: AutomationInterpolation::Linear,
                },
                MixerAutomationPoint {
                    beat: b(4),
                    value: 1.0,
                    outgoing: AutomationInterpolation::Step,
                },
            ],
        )
        .unwrap();
        let dup = transform_mixer_lane_for_splice(
            &linear,
            MixerLaneTarget::Balance,
            0.0,
            Transform::Duplicate {
                start: b(0),
                end: b(4),
            },
        )
        .unwrap();
        // Original [0, 4) still ramps -1.0 -> +1.0 (not flattened to -1.0).
        assert_close(dup.value_at(b(0)), -1.0, "dup orig start");
        assert_close(dup.value_at(b(2)), 0.0, "dup orig mid");
        assert_close(
            dup.value_at(BeatTime::from_raw(b(4).raw() - 1)),
            1.0,
            "dup orig end seam",
        );
        // Duplicated [4, 8) restarts at -1.0 and ramps to +1.0 at beat 8.
        assert_close(dup.value_at(b(4)), -1.0, "dup copy start");
        assert_close(dup.value_at(b(6)), 0.0, "dup copy mid");
        assert_close(dup.value_at(b(8)), 1.0, "dup copy end");

        // Curved send ramp preserves incoming curve endpoint before seam.
        let curve = AutomationInterpolation::Curve(crate::CurveTension::from_millis(500).unwrap());
        let curved = MixerAutomationLane::new(
            MixerLaneTarget::Send(ReturnId(1)),
            vec![
                MixerAutomationPoint {
                    beat: b(0),
                    value: 0.0,
                    outgoing: curve,
                },
                MixerAutomationPoint {
                    beat: b(4),
                    value: 1.0,
                    outgoing: AutomationInterpolation::Step,
                },
            ],
        )
        .unwrap();
        let dup_curve = transform_mixer_lane_for_splice(
            &curved,
            MixerLaneTarget::Send(ReturnId(1)),
            0.0,
            Transform::Duplicate {
                start: b(0),
                end: b(4),
            },
        )
        .unwrap();
        let expected_mid = curve.interpolate(0.0, 1.0, 0.5) as f32;
        assert_close(dup_curve.value_at(b(2)), expected_mid, "curve orig mid");
        assert_close(
            dup_curve.value_at(BeatTime::from_raw(b(4).raw() - 1)),
            1.0,
            "curve orig seam",
        );
        assert_close(dup_curve.value_at(b(4)), 0.0, "curve copy start");
        assert_close(dup_curve.value_at(b(6)), expected_mid, "curve copy mid");
    }

    #[test]
    fn partial_mixer_curves_keep_their_shape_through_cuts() {
        let target = MixerLaneTarget::Balance;
        let point = |at, value, tension| MixerAutomationPoint {
            beat: b(at),
            value,
            outgoing: AutomationInterpolation::Curve(
                crate::CurveTension::from_millis(tension).unwrap(),
            ),
        };
        let lane = MixerAutomationLane::new(
            target,
            vec![point(0, -1.0, -700), point(4, 0.75, 800), point(8, -0.5, 0)],
        )
        .unwrap();
        let splice =
            |transform| transform_mixer_lane_for_splice(&lane, target, 0.0, transform).unwrap();
        let duplicate = splice(Transform::Duplicate {
            start: b(2),
            end: b(6),
        });
        let capture = capture_mixer_lane(&lane, 0.0, b(2), b(6)).unwrap();
        let pasted =
            splice_captured_mixer_lane(&lane, target, 0.0, b(6), b(10), b(4), Some(&capture))
                .unwrap();
        let inserted = splice(Transform::Insert {
            at: b(6),
            end: b(10),
            length: b(4).raw(),
        });
        let original = |at| lane.value_at(b(at)).unwrap();
        for n in 0..=12 {
            let expected = original(if n < 6 { n } else { n - 4 });
            assert_close(duplicate.value_at(b(n)), expected, "duplicate");
            assert_close(pasted.value_at(b(n)), expected, "clipboard");
            let held = if n < 6 {
                n
            } else if n < 10 {
                6
            } else {
                n - 4
            };
            assert_close(inserted.value_at(b(n)), original(held), "insert");
        }
    }

    #[test]
    fn delete_and_reorder_preserve_non_step_mixer_incoming_seams() {
        // Linear balance ramp 0.0 at beat 0 -> 0.8 at beat 8 (0.4 at beat 4).
        let lane = MixerAutomationLane::new(
            MixerLaneTarget::Balance,
            vec![
                MixerAutomationPoint {
                    beat: b(0),
                    value: 0.0,
                    outgoing: AutomationInterpolation::Linear,
                },
                MixerAutomationPoint {
                    beat: b(8),
                    value: 0.8,
                    outgoing: AutomationInterpolation::Step,
                },
            ],
        )
        .unwrap();

        // Deleting [4, 8) leaves [0, 4) ramping 0.0 -> 0.4, then jumping to 0.8 at beat 4.
        let deleted = transform_mixer_lane_for_splice(
            &lane,
            MixerLaneTarget::Balance,
            0.0,
            Transform::Delete {
                start: b(4),
                end: b(8),
            },
        )
        .unwrap();
        assert_close(deleted.value_at(b(2)), 0.2, "delete prefix mid");
        assert_close(
            deleted.value_at(BeatTime::from_raw(b(4).raw() - 1)),
            0.4,
            "delete prefix seam",
        );
        assert_close(deleted.value_at(b(4)), 0.8, "delete suffix start");

        // Reordering [4, 8) before [0, 4) places [4, 8) (0.4 -> 0.8) at [0, 4)
        // and [0, 4) (0.0 -> 0.4) at [4, 8), preserving both seams.
        let placements = [
            MixerPlacement {
                start: b(4),
                end: Some(b(8)),
                destination: b(0),
            },
            MixerPlacement {
                start: b(0),
                end: Some(b(4)),
                destination: b(4),
            },
            MixerPlacement {
                start: b(8),
                end: None,
                destination: b(8),
            },
        ];
        let reordered =
            assemble_mixer_lane(&lane, MixerLaneTarget::Balance, 0.0, &placements).unwrap();
        assert_close(reordered.value_at(b(0)), 0.4, "reorder first start");
        assert_close(reordered.value_at(b(2)), 0.6, "reorder first mid");
        assert_close(
            reordered.value_at(BeatTime::from_raw(b(4).raw() - 1)),
            0.8,
            "reorder first seam",
        );
        assert_close(reordered.value_at(b(4)), 0.0, "reorder second start");
        assert_close(reordered.value_at(b(6)), 0.2, "reorder second mid");
        assert_close(
            reordered.value_at(BeatTime::from_raw(b(8).raw() - 1)),
            0.4,
            "reorder second seam",
        );
        assert_close(reordered.value_at(b(8)), 0.8, "reorder tail");
    }

    #[test]
    fn paste_captured_mixer_lane_preserves_prefix_and_pasted_end_incoming_seams() {
        // Target lane ramps 0.0 -> 0.8 across [0, 8) (value 0.4 at beat 4).
        let target = MixerAutomationLane::new(
            MixerLaneTarget::Send(ReturnId(1)),
            vec![
                MixerAutomationPoint {
                    beat: b(0),
                    value: 0.0,
                    outgoing: AutomationInterpolation::Linear,
                },
                MixerAutomationPoint {
                    beat: b(8),
                    value: 0.8,
                    outgoing: AutomationInterpolation::Step,
                },
            ],
        )
        .unwrap();

        // Captured section ramps 0.1 -> 0.9 across [0, 4).
        let src = MixerAutomationLane::new(
            MixerLaneTarget::Send(ReturnId(1)),
            vec![
                MixerAutomationPoint {
                    beat: b(0),
                    value: 0.1,
                    outgoing: AutomationInterpolation::Linear,
                },
                MixerAutomationPoint {
                    beat: b(4),
                    value: 0.9,
                    outgoing: AutomationInterpolation::Step,
                },
            ],
        )
        .unwrap();
        let captured = capture_mixer_lane(&src, 0.0, b(0), b(4)).unwrap();

        // Paste at beat 4 into non-empty target lane.
        let pasted = splice_captured_mixer_lane(
            &target,
            MixerLaneTarget::Send(ReturnId(1)),
            0.0,
            b(4),
            b(8),
            b(4),
            Some(&captured),
        )
        .unwrap();

        // Prefix [0, 4) preserves 0.0 -> 0.4 (does not bend toward pasted start 0.1).
        assert_close(pasted.value_at(b(2)), 0.2, "paste prefix mid");
        assert_close(
            pasted.value_at(BeatTime::from_raw(b(4).raw() - 1)),
            0.4,
            "paste prefix seam",
        );
        // Pasted [4, 8) preserves 0.1 -> 0.9 (does not bend toward suffix start 0.4).
        assert_close(pasted.value_at(b(4)), 0.1, "paste body start");
        assert_close(pasted.value_at(b(6)), 0.5, "paste body mid");
        assert_close(
            pasted.value_at(BeatTime::from_raw(b(8).raw() - 1)),
            0.9,
            "paste body end seam",
        );
        // Shifted suffix [8, 12) preserves 0.4 -> 0.8.
        assert_close(pasted.value_at(b(8)), 0.4, "paste suffix start");
        assert_close(pasted.value_at(b(10)), 0.6, "paste suffix mid");
        assert_close(pasted.value_at(b(12)), 0.8, "paste suffix end");
    }

    #[test]
    fn splice_captured_mixer_lane_preserves_prefix_anchor_and_empty_lane_closing_seam() {
        let src = MixerAutomationLane::new(
            MixerLaneTarget::Send(ReturnId(1)),
            vec![
                MixerAutomationPoint {
                    beat: b(0),
                    value: 0.9,
                    outgoing: AutomationInterpolation::Step,
                },
                MixerAutomationPoint {
                    beat: b(4),
                    value: 0.7,
                    outgoing: AutomationInterpolation::Step,
                },
            ],
        )
        .unwrap();
        let captured = capture_mixer_lane(&src, 0.0, b(0), b(4)).unwrap();

        // 1. Pasting onto an empty lane at at=4 > 0 must preserve fallback=0.25 across [0, 4)
        //    and close back to fallback=0.25 at end=8.
        let empty = MixerAutomationLane::default();
        let pasted_empty = splice_captured_mixer_lane(
            &empty,
            MixerLaneTarget::Send(ReturnId(1)),
            0.25,
            b(4),
            b(8),
            b(4),
            Some(&captured),
        )
        .unwrap();
        assert_close(pasted_empty.value_at(b(0)), 0.25, "empty prefix beat 0");
        assert_close(pasted_empty.value_at(b(3)), 0.25, "empty prefix beat 3");
        assert_close(pasted_empty.value_at(b(4)), 0.9, "empty pasted start");
        assert_close(pasted_empty.value_at(b(8)), 0.25, "empty closing seam");
        assert_close(pasted_empty.value_at(b(12)), 0.25, "empty suffix hold");

        // 2. Pasting at 0 < at <= source[0].beat (at=4, source[0].beat=6) must preserve
        //    source[0].value=0.3 across [0, 4).
        let late_first = MixerAutomationLane::new(
            MixerLaneTarget::Send(ReturnId(1)),
            vec![
                MixerAutomationPoint {
                    beat: b(6),
                    value: 0.3,
                    outgoing: AutomationInterpolation::Step,
                },
                MixerAutomationPoint {
                    beat: b(10),
                    value: 0.6,
                    outgoing: AutomationInterpolation::Step,
                },
            ],
        )
        .unwrap();
        let pasted_late = splice_captured_mixer_lane(
            &late_first,
            MixerLaneTarget::Send(ReturnId(1)),
            0.0,
            b(4),
            b(8),
            b(4),
            Some(&captured),
        )
        .unwrap();
        assert_close(pasted_late.value_at(b(0)), 0.3, "late prefix beat 0");
        assert_close(pasted_late.value_at(b(3)), 0.3, "late prefix beat 3");
        assert_close(pasted_late.value_at(b(4)), 0.9, "late pasted start");
        assert_close(pasted_late.value_at(b(8)), 0.3, "late suffix start");
        assert_close(pasted_late.value_at(b(14)), 0.6, "late shifted point");
    }
}
