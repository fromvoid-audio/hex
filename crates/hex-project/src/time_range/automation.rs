//! Beat-domain track and device automation transforms for Arrangement
//! time-range edits (`CopyTimeRangeTo`, `DeleteTimeRange`, `MoveTimeRange`,
//! `PasteTimeRange*`, `PasteTimeRangeInto`, `InsertTimeRange*`).
//!
//! Captures and transforms all four track-scoped automation families:
//! 1. Track gain lane (`GainLane`: base envelope + recorded touch spans).
//! 2. Track mixer automation (`balance_lane`, `mute_lane`, `send_lanes`).
//! 3. Track-owned device automation (`midi_processor` + serial `devices`).
//! 4. Bound `NativeSource` device automation (deduplicated per `SourceId`).
//!
//! Every function enforces bounded allocation, checked arithmetic, and the
//! owning per-lane and project-wide point/span caps without panicking.

use crate::arrangement_sections::gain_base_value;
use crate::device_automation::{
    AutomationInterpolation, AutomationPoint, AutomationReadSelection, AutomationValue,
    DeviceAutomation, DeviceAutomationTarget, DeviceAutomationTouchSpan,
    MAX_DEVICE_AUTOMATION_LANES, MAX_DEVICE_AUTOMATION_POINTS_PER_LANE,
    MAX_DEVICE_AUTOMATION_TOUCH_SPANS, base_sample,
};
use crate::{
    BeatTime, Device, DeviceId, GainInterpolation, GainLane, GainPoint, GainTouchSpan, Invalid,
    MAX_GAIN_POINTS, MAX_GAIN_TOUCH_SPANS_PER_TRACK, MAX_MIXER_AUTOMATION_POINTS,
    MAX_MIXER_AUTOMATION_POINTS_PER_LANE, MixerAutomationLane, MixerAutomationPoint,
    MixerLaneTarget, Project, ReturnId, SourceId, TrackId, validate_mixer_points,
};
use std::collections::{BTreeMap, BTreeSet};

/// Whether a time-range edit transforms track/device automation alongside clips
/// (`Follow`) or leaves all automation untouched (`Locked`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutomationPolicy {
    Follow,
    Locked,
}

/// Captured automation payload carried inside `RangeClipboard`.
#[derive(Clone, Debug, Default)]
pub(crate) struct CapturedTrackAutomation {
    source_beat_len: u64,
    rows: Vec<CapturedRowAutomation>,
}

#[derive(Clone, Debug)]
struct CapturedRowAutomation {
    source_track: TrackId,
    gain: CapturedGainLane,
    balance: Option<CapturedMixerLane>,
    mute: Option<CapturedMixerLane>,
    sends: Vec<(ReturnId, CapturedMixerLane)>,
    devices: BTreeMap<DeviceId, Vec<CapturedDeviceLane>>,
}

#[derive(Clone, Debug, Default)]
struct CapturedGainLane {
    base: Option<CapturedGainBase>,
    spans: Vec<GainTouchSpan>,
}

#[derive(Clone, Debug)]
struct CapturedGainBase {
    start_gain: f32,
    start_outgoing: GainInterpolation,
    end_incoming: f32,
    interior: Vec<GainPoint>,
}

#[derive(Clone, Debug)]
struct CapturedMixerLane {
    start_value: f32,
    start_outgoing: AutomationInterpolation,
    end_incoming: f32,
    interior: Vec<MixerAutomationPoint>,
}

#[derive(Clone, Debug)]
struct CapturedDeviceLane {
    read_selection: AutomationReadSelection,
    target: DeviceAutomationTarget,
    vst3_class: Option<[u8; 16]>,
    points: Option<CapturedDevicePoints>,
    touch: Vec<DeviceAutomationTouchSpan>,
}

#[derive(Clone, Debug)]
struct CapturedDevicePoints {
    start_value: AutomationValue,
    start_outgoing: AutomationInterpolation,
    end_incoming: AutomationValue,
    interior: Vec<AutomationPoint>,
}

fn frame_range_to_beats(
    project: &Project,
    start_frame: u64,
    end_frame: u64,
) -> Result<Option<(BeatTime, BeatTime)>, Invalid> {
    let start = project.tempo_map().frame_to_beat(start_frame)?;
    let end = project.tempo_map().frame_to_beat(end_frame)?;
    if start >= end {
        return Ok(None);
    }
    Ok(Some((start, end)))
}

fn map_relative_beat(
    rel_raw: u64,
    src_len_raw: u64,
    dst_start: BeatTime,
    dst_len_raw: u64,
) -> Result<BeatTime, Invalid> {
    let offset = if src_len_raw == dst_len_raw {
        rel_raw
    } else if src_len_raw == 0 || dst_len_raw == 0 {
        0
    } else {
        let scaled = ((u128::from(rel_raw) * u128::from(dst_len_raw)) / u128::from(src_len_raw))
            .min(u128::from(dst_len_raw.saturating_sub(1)));
        u64::try_from(scaled).map_err(|_| Invalid("automation beat scaling overflow"))?
    };
    dst_start
        .raw()
        .checked_add(offset)
        .map(BeatTime::from_raw)
        .ok_or(Invalid("automation destination beat overflow"))
}

fn simplify_gain_seam(incoming: f32, outgoing: f32) -> Option<f32> {
    (incoming.to_bits() != outgoing.to_bits()).then_some(incoming)
}

/// Capture automation slices for `rows` across `[start_frame, end_frame)`.
pub(crate) fn capture_range_automation(
    project: &Project,
    rows: &[TrackId],
    start_frame: u64,
    end_frame: u64,
) -> Result<CapturedTrackAutomation, Invalid> {
    let Some((start, end)) = frame_range_to_beats(project, start_frame, end_frame)? else {
        return Ok(CapturedTrackAutomation::default());
    };
    let source_beat_len = end.raw() - start.raw();
    let mut captured_rows = Vec::new();
    captured_rows
        .try_reserve_exact(rows.len())
        .map_err(|_| Invalid("could not reserve captured track automation"))?;

    for &track_id in rows {
        let track = project
            .track(track_id)
            .ok_or(Invalid("time selection track no longer exists"))?;
        let gain = capture_gain_lane(&track.gain_lane, track.gain(), start, end)?;
        let balance = capture_mixer_lane(&track.balance_lane, start, end)?;
        let mute = capture_mixer_lane(&track.mute_lane, start, end)?;
        let mut sends = Vec::new();
        for (return_id, lane) in &track.send_lanes {
            if let Some(captured_send) = capture_mixer_lane(lane, start, end)? {
                sends
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve captured send automation"))?;
                sends.push((*return_id, captured_send));
            }
        }
        let mut devices = BTreeMap::new();
        for device in track.owned_devices() {
            capture_device_automation(device, start, end, &mut devices)?;
        }
        if let Some(source_id) = track.source_id()
            && let Some(source) = project.native_source(source_id)
        {
            for device in source.devices() {
                capture_device_automation(device, start, end, &mut devices)?;
            }
        }
        captured_rows.push(CapturedRowAutomation {
            source_track: track_id,
            gain,
            balance,
            mute,
            sends,
            devices,
        });
    }

    Ok(CapturedTrackAutomation {
        source_beat_len,
        rows: captured_rows,
    })
}

/// Clear automation inside `[start_frame, end_frame)` on `rows` while preserving
/// curves outside the interval.
pub(crate) fn clear_range_automation(
    project: &mut Project,
    rows: &[TrackId],
    start_frame: u64,
    end_frame: u64,
) -> Result<(), Invalid> {
    let Some((start, end)) = frame_range_to_beats(project, start_frame, end_frame)? else {
        return Ok(());
    };
    let mut seen_sources = BTreeSet::<SourceId>::new();
    for &track_id in rows {
        let source_id = {
            let track = project.track_mut(track_id)?;
            let fallback_gain = track.gain;
            if !track.gain_lane.base().is_empty() || !track.gain_lane.spans().is_empty() {
                track.gain_lane = clear_gain_lane(&track.gain_lane, fallback_gain, start, end)?;
            }
            if !track.balance_lane.is_empty() {
                track.balance_lane =
                    clear_mixer_lane(&track.balance_lane, MixerLaneTarget::Balance, start, end)?;
            }
            if !track.mute_lane.is_empty() {
                track.mute_lane =
                    clear_mixer_lane(&track.mute_lane, MixerLaneTarget::Mute, start, end)?;
            }
            let mut next_sends = Vec::new();
            for (return_id, lane) in &track.send_lanes {
                let cleared =
                    clear_mixer_lane(lane, MixerLaneTarget::Send(*return_id), start, end)?;
                if !cleared.is_empty() {
                    next_sends
                        .try_reserve(1)
                        .map_err(|_| Invalid("could not reserve send automation"))?;
                    next_sends.push((*return_id, cleared));
                }
            }
            track.send_lanes = next_sends;
            for device in track.owned_devices_mut() {
                clear_device_automation(device, start, end)?;
            }
            track.source_id()
        };
        if let Some(source_id) = source_id
            && seen_sources.insert(source_id)
        {
            project.edit_native_source_devices(source_id, |device| {
                clear_device_automation(device, start, end)
            })?;
        }
    }
    validate_project_automation_budgets(project)
}

/// Overwrite automation on `rows` over `[dst_start_frame, dst_end_frame)` with `captured`.
pub(crate) fn overwrite_range_automation(
    project: &mut Project,
    captured: &CapturedTrackAutomation,
    rows: &[TrackId],
    dst_start_frame: u64,
    dst_end_frame: u64,
) -> Result<(), Invalid> {
    let Some((dst_start, dst_end)) = frame_range_to_beats(project, dst_start_frame, dst_end_frame)?
    else {
        return Ok(());
    };
    if captured.rows.len() != rows.len() {
        return Ok(());
    }
    let src_len_raw = captured.source_beat_len;
    let mut seen_sources = BTreeSet::<SourceId>::new();
    for (row_index, &track_id) in rows.iter().enumerate() {
        let captured_row = &captured.rows[row_index];
        overwrite_single_row(
            project,
            track_id,
            captured_row,
            src_len_raw,
            dst_start,
            dst_end,
            &mut seen_sources,
        )?;
    }
    validate_project_automation_budgets(project)
}

/// Overwrite automation on matched destination tracks by tiling `captured` across
/// `[target_start_frame, target_end_frame)` (matching `PasteTimeRangeInto`).
pub(crate) fn overwrite_tiled_range_automation(
    project: &mut Project,
    captured: &CapturedTrackAutomation,
    matched: &[(usize, TrackId)],
    clipboard_duration: u64,
    target_start_frame: u64,
    target_end_frame: u64,
) -> Result<(), Invalid> {
    if clipboard_duration == 0 || target_start_frame >= target_end_frame || captured.rows.is_empty()
    {
        return Ok(());
    }
    let mut tile_start = target_start_frame;
    while tile_start < target_end_frame {
        let tile_frames = (target_end_frame - tile_start).min(clipboard_duration);
        let tile_end = tile_start
            .checked_add(tile_frames)
            .ok_or(Invalid("tiled automation end overflow"))?;
        let Some((dst_start, dst_end)) = frame_range_to_beats(project, tile_start, tile_end)?
        else {
            tile_start = tile_end;
            continue;
        };
        let prefix_len_raw = if tile_frames == clipboard_duration {
            captured.source_beat_len
        } else {
            let scaled = (u128::from(captured.source_beat_len) * u128::from(tile_frames))
                / u128::from(clipboard_duration);
            u64::try_from(scaled).map_err(|_| Invalid("tiled automation prefix overflow"))?
        };
        let mut seen_sources = BTreeSet::<SourceId>::new();
        for &(row_index, dst_track) in matched {
            let Some(captured_row) = captured.rows.get(row_index) else {
                continue;
            };
            if tile_frames == clipboard_duration {
                overwrite_single_row(
                    project,
                    dst_track,
                    captured_row,
                    captured.source_beat_len,
                    dst_start,
                    dst_end,
                    &mut seen_sources,
                )?;
            } else if prefix_len_raw > 0 {
                let sliced = slice_captured_row_prefix(
                    captured_row,
                    captured.source_beat_len,
                    prefix_len_raw,
                )?;
                overwrite_single_row(
                    project,
                    dst_track,
                    &sliced,
                    prefix_len_raw,
                    dst_start,
                    dst_end,
                    &mut seen_sources,
                )?;
            }
        }
        tile_start = tile_end;
    }
    validate_project_automation_budgets(project)
}

/// Shift automation on `rows` at and after `at_frame` right by `duration_frames`
/// (opening a gap before `InsertTimeRange*` pastes into `[at_frame, at_frame + duration_frames)`).
pub(crate) fn insert_gap_automation(
    project: &mut Project,
    rows: &[TrackId],
    at_frame: u64,
    duration_frames: u64,
) -> Result<(), Invalid> {
    let end_frame = at_frame
        .checked_add(duration_frames)
        .ok_or(Invalid("insert automation end overflow"))?;
    let Some((at_beat, end_beat)) = frame_range_to_beats(project, at_frame, end_frame)? else {
        return Ok(());
    };
    let gap_raw = end_beat.raw() - at_beat.raw();
    let mut seen_sources = BTreeSet::<SourceId>::new();
    for &track_id in rows {
        let source_id = {
            let track = project.track_mut(track_id)?;
            let fallback_gain = track.gain;
            if !track.gain_lane.base().is_empty() || !track.gain_lane.spans().is_empty() {
                track.gain_lane =
                    insert_gap_gain_lane(&track.gain_lane, fallback_gain, at_beat, gap_raw)?;
            }
            if !track.balance_lane.is_empty() {
                track.balance_lane = insert_gap_mixer_lane(
                    &track.balance_lane,
                    MixerLaneTarget::Balance,
                    at_beat,
                    gap_raw,
                )?;
            }
            if !track.mute_lane.is_empty() {
                track.mute_lane = insert_gap_mixer_lane(
                    &track.mute_lane,
                    MixerLaneTarget::Mute,
                    at_beat,
                    gap_raw,
                )?;
            }
            for (return_id, lane) in &mut track.send_lanes {
                *lane = insert_gap_mixer_lane(
                    lane,
                    MixerLaneTarget::Send(*return_id),
                    at_beat,
                    gap_raw,
                )?;
            }
            for device in track.owned_devices_mut() {
                insert_gap_device_automation(device, at_beat, gap_raw)?;
            }
            track.source_id()
        };
        if let Some(source_id) = source_id
            && seen_sources.insert(source_id)
        {
            project.edit_native_source_devices(source_id, |device| {
                insert_gap_device_automation(device, at_beat, gap_raw)
            })?;
        }
    }
    validate_project_automation_budgets(project)
}

fn overwrite_single_row(
    project: &mut Project,
    track_id: TrackId,
    captured_row: &CapturedRowAutomation,
    src_len_raw: u64,
    dst_start: BeatTime,
    dst_end: BeatTime,
    seen_sources: &mut BTreeSet<SourceId>,
) -> Result<(), Invalid> {
    let same_track = track_id == captured_row.source_track;
    let valid_returns: BTreeSet<ReturnId> = project.returns.iter().map(|bus| bus.id).collect();
    let source_id = {
        let track = project.track_mut(track_id)?;
        let fallback_gain = track.gain;
        if !track.gain_lane.base().is_empty()
            || !track.gain_lane.spans().is_empty()
            || captured_row.gain.base.is_some()
            || !captured_row.gain.spans.is_empty()
        {
            track.gain_lane = overwrite_gain_lane(
                &track.gain_lane,
                fallback_gain,
                &captured_row.gain,
                src_len_raw,
                dst_start,
                dst_end,
            )?;
        }
        if !track.balance_lane.is_empty() || captured_row.balance.is_some() {
            track.balance_lane = overwrite_mixer_lane(
                &track.balance_lane,
                MixerLaneTarget::Balance,
                track.balance,
                captured_row.balance.as_ref(),
                src_len_raw,
                dst_start,
                dst_end,
            )?;
        }
        if !track.mute_lane.is_empty() || captured_row.mute.is_some() {
            let mute_fallback = if track.muted { 1.0 } else { 0.0 };
            track.mute_lane = overwrite_mixer_lane(
                &track.mute_lane,
                MixerLaneTarget::Mute,
                mute_fallback,
                captured_row.mute.as_ref(),
                src_len_raw,
                dst_start,
                dst_end,
            )?;
        }
        overwrite_send_lanes(
            track,
            &valid_returns,
            &captured_row.sends,
            src_len_raw,
            dst_start,
            dst_end,
        )?;
        for device in track.owned_devices_mut() {
            overwrite_device_automation(
                device,
                captured_row.devices.get(&device.id()),
                same_track,
                src_len_raw,
                dst_start,
                dst_end,
            )?;
        }
        track.source_id()
    };
    if let Some(source_id) = source_id
        && seen_sources.insert(source_id)
    {
        project.edit_native_source_devices(source_id, |device| {
            overwrite_device_automation(
                device,
                captured_row.devices.get(&device.id()),
                same_track,
                src_len_raw,
                dst_start,
                dst_end,
            )
        })?;
    }
    Ok(())
}

fn validate_project_automation_budgets(project: &Project) -> Result<(), Invalid> {
    let mut total_gain_units = 0_usize;
    for track in &project.tracks {
        let units = track.gain_lane.units()?;
        total_gain_units = total_gain_units
            .checked_add(units)
            .ok_or(Invalid("gain lane count overflow"))?;
        if total_gain_units > MAX_GAIN_POINTS {
            return Err(Invalid("project gain lane limit reached"));
        }
    }
    if project.mixer_automation_point_count()? > MAX_MIXER_AUTOMATION_POINTS {
        return Err(Invalid("project mixer automation point limit reached"));
    }
    project.validate_device_automation()
}

// ---------------------------------------------------------------------------
// Prefix slicing for partial tiles in PasteTimeRangeInto
// ---------------------------------------------------------------------------

fn slice_captured_row_prefix(
    row: &CapturedRowAutomation,
    src_len_raw: u64,
    prefix_len_raw: u64,
) -> Result<CapturedRowAutomation, Invalid> {
    let limit = BeatTime::from_raw(prefix_len_raw);
    let gain_base = row.gain.base.as_ref().map(|base| {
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
    let mut gain_spans = Vec::new();
    for span in &row.gain.spans {
        let b = span.end.min(limit);
        if span.start < b {
            gain_spans
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve sliced gain touch spans"))?;
            gain_spans.push(span.fragment(span.start, b)?);
        }
    }
    let balance = row
        .balance
        .as_ref()
        .map(|lane| slice_captured_mixer_lane(lane, src_len_raw, limit));
    let mute = row
        .mute
        .as_ref()
        .map(|lane| slice_captured_mixer_lane(lane, src_len_raw, limit));
    let mut sends = Vec::new();
    for (ret, lane) in &row.sends {
        sends
            .try_reserve(1)
            .map_err(|_| Invalid("could not reserve sliced send automation"))?;
        sends.push((*ret, slice_captured_mixer_lane(lane, src_len_raw, limit)));
    }
    let mut devices = BTreeMap::new();
    for (&device_id, lanes) in &row.devices {
        let mut sliced_lanes = Vec::new();
        for lane in lanes {
            let points = lane
                .points
                .as_ref()
                .map(|cp| slice_captured_device_points(cp, src_len_raw, limit))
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
            devices.insert(device_id, sliced_lanes);
        }
    }
    Ok(CapturedRowAutomation {
        source_track: row.source_track,
        gain: CapturedGainLane {
            base: gain_base,
            spans: gain_spans,
        },
        balance,
        mute,
        sends,
        devices,
    })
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

fn slice_captured_mixer_lane(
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

fn slice_captured_device_points(
    cp: &CapturedDevicePoints,
    src_len_raw: u64,
    limit: BeatTime,
) -> Result<CapturedDevicePoints, Invalid> {
    let mut prev_beat = BeatTime::ZERO;
    let mut prev_val = cp.start_value;
    let mut prev_out = cp.start_outgoing;
    let mut end_incoming = None;
    for point in &cp.interior {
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
                    AutomationValue::new(prev_out.interpolate(
                        f64::from(prev_val.get()),
                        f64::from(point.value.get()),
                        frac,
                    ) as f32)?
                }
            });
            break;
        }
    }
    let end_incoming = match end_incoming {
        Some(value) => value,
        None => {
            if prev_out == AutomationInterpolation::Step {
                prev_val
            } else {
                let span = src_len_raw.saturating_sub(prev_beat.raw());
                if span == 0 {
                    cp.end_incoming
                } else {
                    let frac = (limit.raw().saturating_sub(prev_beat.raw())) as f64 / span as f64;
                    AutomationValue::new(prev_out.interpolate(
                        f64::from(prev_val.get()),
                        f64::from(cp.end_incoming.get()),
                        frac,
                    ) as f32)?
                }
            }
        }
    };
    Ok(CapturedDevicePoints {
        start_value: cp.start_value,
        start_outgoing: cp.start_outgoing,
        end_incoming,
        interior: cp
            .interior
            .iter()
            .copied()
            .filter(|point| point.beat < limit)
            .collect(),
    })
}

// ---------------------------------------------------------------------------
// 1. Track GainLane transforms
// ---------------------------------------------------------------------------

fn capture_gain_lane(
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
        points.push(GainPoint {
            incoming_gain: None,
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

fn clear_gain_lane(
    lane: &GainLane,
    fallback: f32,
    start: BeatTime,
    end: BeatTime,
) -> Result<GainLane, Invalid> {
    let points = clear_gain_base(lane.base(), fallback, start, end)?;
    let spans = clear_gain_spans(lane.spans(), start, end)?;
    GainLane::new(points, spans, lane.recording_epoch())
}

fn overwrite_gain_lane(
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
                let incoming = if dst_start > BeatTime::ZERO && prefix_end > 0 {
                    let left_val = gain_base_value(existing, fallback, dst_start, true).0;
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

fn insert_gap_gain_lane(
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

fn capture_mixer_lane(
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

fn clear_mixer_lane(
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
        points.push(MixerAutomationPoint {
            beat: end,
            value: right_val,
            outgoing: right_out,
        });
    }

    points.extend_from_slice(&source[suffix_start..]);
    MixerAutomationLane::new(target, points)
}

fn overwrite_mixer_lane(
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
        let left_val = if prefix_end > 0 {
            mixer_sample(existing, dst_start, true)
                .ok_or(Invalid("missing mixer overwrite left boundary"))?
                .0
        } else {
            cp.start_value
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

fn overwrite_send_lanes(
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

fn insert_gap_mixer_lane(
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

fn capture_device_automation(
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
            let (start_value, start_outgoing) = base_sample(&lane.points, start, false)
                .ok_or(Invalid("missing device automation capture start"))?;
            let (end_incoming, _) = base_sample(&lane.points, end, true)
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
                    ..*point
                });
            }
            Some(CapturedDevicePoints {
                start_value,
                start_outgoing,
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

fn clear_device_points(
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

    if has_prefix && has_suffix {
        let (left_val, _) = base_sample(source, start, true)
            .ok_or(Invalid("missing device clear left boundary"))?;
        push_device_point(
            &mut points,
            AutomationPoint {
                beat: start,
                value: left_val,
                outgoing: AutomationInterpolation::Step,
            },
        );
        let (right_val, right_out) = base_sample(source, end, false)
            .ok_or(Invalid("missing device clear right boundary"))?;
        push_device_point(
            &mut points,
            AutomationPoint {
                beat: end,
                value: right_val,
                outgoing: right_out,
            },
        );
    } else if has_prefix {
        let (left_val, _) = base_sample(source, start, true)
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
        let (right_val, right_out) = base_sample(source, end, false)
            .ok_or(Invalid("missing device clear right boundary"))?;
        push_device_point(
            &mut points,
            AutomationPoint {
                beat: end,
                value: right_val,
                outgoing: right_out,
            },
        );
    }

    points.extend_from_slice(&source[suffix_start..]);
    if points.len() > MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
        return Err(Invalid("device automation envelope needs 1..1024 points"));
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

fn clear_device_automation(
    device: &mut Device,
    start: BeatTime,
    end: BeatTime,
) -> Result<(), Invalid> {
    if device.automation.is_empty() {
        return Ok(());
    }
    for lane in &mut device.automation {
        if !lane.points.is_empty() {
            lane.points = clear_device_points(&lane.points, start, end)?;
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
    existing: &[AutomationPoint],
    captured: Option<&CapturedDevicePoints>,
    src_len_raw: u64,
    dst_start: BeatTime,
    dst_end: BeatTime,
) -> Result<Vec<AutomationPoint>, Invalid> {
    let Some(cp) = captured else {
        return clear_device_points(existing, dst_start, dst_end);
    };
    let dst_len_raw = dst_end.raw() - dst_start.raw();
    let mut points = Vec::new();
    points
        .try_reserve(existing.len() + cp.interior.len() + 6)
        .map_err(|_| Invalid("could not reserve overwritten device automation points"))?;

    if !existing.is_empty() {
        let prefix_end = existing.partition_point(|point| point.beat < dst_start);
        points.extend_from_slice(&existing[..prefix_end]);
        if prefix_end > 0
            && points
                .last()
                .is_some_and(|last| last.outgoing != AutomationInterpolation::Step)
        {
            let (incoming, _) = base_sample(existing, dst_start, true)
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
        let (right_val, right_out) = base_sample(existing, dst_end, false)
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
                outgoing: right_out,
            },
        );
        points.extend_from_slice(&existing[suffix_start..]);
    }

    if points.len() > MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
        return Err(Invalid("device automation envelope needs 1..1024 points"));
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

fn overwrite_device_automation(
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
            Some(cp) => overwrite_device_points(&[], Some(cp), src_len_raw, dst_start, dst_end)?,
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

fn insert_gap_device_automation(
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

            let crosses = split > 0
                && split < source.len()
                && source[split - 1].outgoing != AutomationInterpolation::Step;
            if crosses {
                let (left_val, _) = base_sample(source, at_beat, true)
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
                    let (right_val, right_out) = base_sample(source, at_beat, false)
                        .ok_or(Invalid("missing device gap right boundary"))?;
                    push_device_point(
                        &mut points,
                        AutomationPoint {
                            beat: end_beat,
                            value: right_val,
                            outgoing: right_out,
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
                return Err(Invalid("device automation envelope needs 1..1024 points"));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Created, Editor, GainTouchContext, GainTouchStep, TimeRange};
    use hex_lattice_contract::{DeviceTypeId, NativeDeviceState, ParameterId};
    use std::sync::Arc;

    // 48 kHz at default 120 BPM -> 1 quarter beat = 24_000 frames.
    const BEAT_FRAMES: u64 = 24_000;

    fn beat(quarters: u64) -> BeatTime {
        BeatTime::from_quarters(quarters).unwrap()
    }

    fn half_beat(halves: u64) -> BeatTime {
        BeatTime::from_raw(halves * (BeatTime::from_quarters(1).unwrap().raw() / 2))
    }

    fn gain_pt(b: BeatTime, gain: f32, outgoing: GainInterpolation) -> GainPoint {
        GainPoint {
            incoming_gain: None,
            beat: b,
            gain,
            outgoing,
        }
    }

    fn mix_pt(b: BeatTime, value: f32, outgoing: AutomationInterpolation) -> MixerAutomationPoint {
        MixerAutomationPoint {
            beat: b,
            value,
            outgoing,
        }
    }

    fn dev_pt(b: BeatTime, value: f32, outgoing: AutomationInterpolation) -> AutomationPoint {
        AutomationPoint {
            beat: b,
            value: AutomationValue::new(value).unwrap(),
            outgoing,
        }
    }

    fn touch_context(epoch: u64, gesture_serial: u64) -> GainTouchContext {
        GainTouchContext {
            recording_epoch: epoch,
            project_generation: 1,
            canonical_revision: 1,
            audio_revision: 1,
            transport_epoch: 1,
            gesture_epoch: 1,
            gesture_serial,
            sample_rate: 48_000,
            loop_pass: 1,
        }
    }

    fn touch_span(
        start: BeatTime,
        end: BeatTime,
        gain: f32,
        epoch: u64,
        serial: u64,
    ) -> GainTouchSpan {
        GainTouchSpan {
            source_start: start,
            start,
            end,
            context: touch_context(epoch, serial),
            steps: vec![GainTouchStep {
                beat: start,
                gain,
                origin_beat: start,
                source_sequence: 1,
            }],
        }
    }

    fn synth_state() -> NativeDeviceState {
        NativeDeviceState::new(DeviceTypeId::from_static("hex.synth.basic"), 1, vec![1]).unwrap()
    }

    fn fx_state() -> NativeDeviceState {
        NativeDeviceState::new(DeviceTypeId::from_static("hex.fx.gain"), 1, vec![1]).unwrap()
    }

    fn automated_fixture() -> (Editor, TrackId, TrackId, ReturnId, DeviceId, DeviceId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let Created::Track(track_a) = editor
            .execute(Command::AddTrack {
                name: "lead".into(),
            })
            .unwrap()
        else {
            panic!("expected track a");
        };
        let Created::Track(track_b) = editor
            .execute(Command::AddTrack { name: "pad".into() })
            .unwrap()
        else {
            panic!("expected track b");
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::AddReturnTrack {
                name: "reverb".into(),
            })
            .unwrap()
        else {
            panic!("expected return track");
        };
        editor
            .execute(Command::SetReturnSend {
                track: track_a,
                return_track: ret,
                gain: 0.4,
            })
            .unwrap();
        // Add an owned audio effect on track_a.
        let Created::Device(fx) = editor
            .execute(Command::InsertDevice {
                track: track_a,
                before: None,
                state: fx_state(),
            })
            .unwrap()
        else {
            panic!("expected fx device");
        };
        // Add a NativeSource instrument and bind it to track_a.
        let Created::NativeSource(source_id) = editor
            .execute(Command::CreateNativeSource {
                name: "synth".into(),
                devices: vec![synth_state()],
                instrument_index: 0,
            })
            .unwrap()
        else {
            panic!("expected native source");
        };
        editor
            .execute(Command::BindTrackSource {
                track: track_a,
                source: Some(source_id),
            })
            .unwrap();
        let instrument = editor
            .project()
            .native_source(source_id)
            .unwrap()
            .instrument()
            .id();
        // Place a MIDI clip on beats [0, 2) so clip edits are observable too.
        editor
            .execute(Command::PlaceMidiClip {
                track: track_a,
                start: beat(0),
                length: beat(2),
            })
            .unwrap();
        // Author gain envelope, balance, mute, send, owned FX, and instrument automation.
        editor
            .execute(Command::ReplaceTrackGainEnvelope {
                track: track_a,
                points: vec![
                    gain_pt(beat(0), 0.2, GainInterpolation::Linear),
                    gain_pt(beat(2), 0.8, GainInterpolation::Step),
                ],
            })
            .unwrap();
        editor
            .execute(Command::SpliceGainTouch {
                track: track_a,
                expected_epoch: 0,
                span: touch_span(beat(0), beat(1), 1.25, 1, 1),
            })
            .unwrap();
        editor
            .execute(Command::SetTrackMixerAutomation {
                track: track_a,
                target: MixerLaneTarget::Balance,
                points: vec![
                    mix_pt(beat(0), -0.5, AutomationInterpolation::Linear),
                    mix_pt(beat(2), 0.5, AutomationInterpolation::Step),
                ],
            })
            .unwrap();
        editor
            .execute(Command::SetTrackMixerAutomation {
                track: track_a,
                target: MixerLaneTarget::Mute,
                points: vec![
                    mix_pt(beat(0), 0.0, AutomationInterpolation::Step),
                    mix_pt(beat(1), 1.0, AutomationInterpolation::Step),
                ],
            })
            .unwrap();
        editor
            .execute(Command::SetTrackMixerAutomation {
                track: track_a,
                target: MixerLaneTarget::Send(ret),
                points: vec![
                    mix_pt(beat(0), 0.1, AutomationInterpolation::Linear),
                    mix_pt(beat(2), 0.9, AutomationInterpolation::Step),
                ],
            })
            .unwrap();
        for device in [fx, instrument] {
            editor
                .execute(Command::ReplaceDeviceAutomation {
                    device,
                    parameter: ParameterId::from_static(1),
                    points: vec![
                        dev_pt(beat(0), 0.2, AutomationInterpolation::Linear),
                        dev_pt(beat(2), 0.8, AutomationInterpolation::Step),
                    ],
                })
                .unwrap();
        }
        (editor, track_a, track_b, ret, fx, instrument)
    }

    fn eval_gain(project: &Project, track: TrackId, at: BeatTime) -> f32 {
        let track = project.track(track).unwrap();
        track
            .gain_lane
            .touch_gain_at(at)
            .unwrap_or_else(|| gain_base_value(track.gain_lane.base(), track.gain(), at, false).0)
    }

    fn eval_device(project: &Project, device: DeviceId, at: BeatTime) -> f32 {
        project.device(device).unwrap().automation()[0]
            .value_at(at)
            .unwrap()
            .get()
    }

    #[test]
    fn copy_time_range_to_duplicates_all_four_automation_families_and_undoes_cleanly() {
        let (mut editor, track_a, _, ret, fx, instrument) = automated_fixture();
        let before = editor.project().clone();
        let range = TimeRange::new(vec![track_a], 0, 2 * BEAT_FRAMES).unwrap();

        editor
            .execute(Command::CopyTimeRangeTo {
                range,
                track: track_a,
                frame: 2 * BEAT_FRAMES,
            })
            .unwrap();

        let p = editor.project();
        // Clip duplicated onto [2, 4).
        assert_eq!(p.track(track_a).unwrap().midi_clips().len(), 2);
        // Gain touch span duplicated into [2, 3), base ramp duplicated into [2, 4).
        assert!((eval_gain(p, track_a, half_beat(1)) - 1.25).abs() < 1e-4);
        assert!((eval_gain(p, track_a, half_beat(5)) - 1.25).abs() < 1e-4);
        assert!((eval_gain(p, track_a, half_beat(7)) - 0.65).abs() < 1e-3);
        // Balance ramp [-0.5 -> 0.5] duplicated at [2, 4): midpoint at beat 3 is 0.0.
        let bal = p
            .track(track_a)
            .unwrap()
            .balance_lane
            .value_at(beat(3))
            .unwrap();
        assert!(bal.abs() < 1e-3, "expected ~0.0, got {bal}");
        // Mute step duplicated: 0.0 at beat 2, 1.0 at beat 3.
        assert_eq!(
            p.track(track_a).unwrap().mute_lane.value_at(beat(2)),
            Some(0.0)
        );
        assert_eq!(
            p.track(track_a).unwrap().mute_lane.value_at(beat(3)),
            Some(1.0)
        );
        // Send ramp [0.1 -> 0.9] duplicated: midpoint at beat 3 is 0.5.
        let send = p
            .track(track_a)
            .unwrap()
            .send_lane(ret)
            .unwrap()
            .value_at(beat(3))
            .unwrap();
        assert!((send - 0.5).abs() < 1e-3, "expected ~0.5, got {send}");
        // Owned FX and bound NativeSource instrument automation duplicated: midpoint at beat 3 is 0.5.
        assert!((eval_device(p, fx, beat(3)) - 0.5).abs() < 1e-3);
        assert!((eval_device(p, instrument, beat(3)) - 0.5).abs() < 1e-3);

        // Undo & Redo round-trip (history retains monotonic `next_id`).
        let after = p.clone();
        assert!(editor.undo());
        assert_eq!(editor.project().tracks(), before.tracks());
        assert_eq!(editor.project().native_sources(), before.native_sources());
        assert!(editor.redo());
        assert_eq!(editor.project().tracks(), after.tracks());
        assert_eq!(editor.project().native_sources(), after.native_sources());
    }

    #[test]
    fn delete_time_range_clears_interior_while_preserving_outside_curves_and_clears_full_lane() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::AddTrack { name: "t".into() })
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Device(fx) = editor
            .execute(Command::InsertDevice {
                track,
                before: None,
                state: fx_state(),
            })
            .unwrap()
        else {
            panic!("fx");
        };
        editor
            .execute(Command::ReplaceTrackGainEnvelope {
                track,
                points: vec![
                    gain_pt(beat(0), 0.0, GainInterpolation::Linear),
                    gain_pt(beat(4), 1.0, GainInterpolation::Step),
                ],
            })
            .unwrap();
        editor
            .execute(Command::SetTrackMixerAutomation {
                track,
                target: MixerLaneTarget::Balance,
                points: vec![
                    mix_pt(beat(0), -1.0, AutomationInterpolation::Linear),
                    mix_pt(beat(4), 1.0, AutomationInterpolation::Step),
                ],
            })
            .unwrap();
        editor
            .execute(Command::ReplaceDeviceAutomation {
                device: fx,
                parameter: ParameterId::from_static(1),
                points: vec![
                    dev_pt(beat(0), 0.0, AutomationInterpolation::Linear),
                    dev_pt(beat(4), 1.0, AutomationInterpolation::Step),
                ],
            })
            .unwrap();

        // Delete middle [1, 3): prefix [0, 1) and suffix [3, 4) stay intact, interior holds left limit.
        editor
            .execute(Command::DeleteTimeRange {
                range: TimeRange::new(vec![track], BEAT_FRAMES, 3 * BEAT_FRAMES).unwrap(),
            })
            .unwrap();
        let p = editor.project();
        assert!((eval_gain(p, track, half_beat(1)) - 0.125).abs() < 1e-3);
        assert!((eval_gain(p, track, beat(2)) - 0.25).abs() < 1e-3);
        assert!((eval_gain(p, track, half_beat(7)) - 0.875).abs() < 1e-3);
        assert!(
            (p.track(track)
                .unwrap()
                .balance_lane
                .value_at(half_beat(1))
                .unwrap()
                - (-0.75))
                .abs()
                < 1e-3
        );
        assert!(
            (p.track(track)
                .unwrap()
                .balance_lane
                .value_at(half_beat(7))
                .unwrap()
                - 0.75)
                .abs()
                < 1e-3
        );
        assert!((eval_device(p, fx, half_beat(1)) - 0.125).abs() < 1e-3);
        assert!((eval_device(p, fx, beat(2)) - 0.25).abs() < 1e-3);
        assert!((eval_device(p, fx, half_beat(7)) - 0.875).abs() < 1e-3);

        // Delete full covering range [0, 5): clears every lane completely.
        editor
            .execute(Command::DeleteTimeRange {
                range: TimeRange::new(vec![track], 0, 5 * BEAT_FRAMES).unwrap(),
            })
            .unwrap();
        let p = editor.project();
        assert!(p.track(track).unwrap().gain_envelope().is_empty());
        assert!(p.track(track).unwrap().balance_lane.is_empty());
        assert!(p.device(fx).unwrap().automation().is_empty());
    }

    #[test]
    fn with_locked_automation_preserves_automation_across_all_time_range_commands() {
        let (mut editor, track_a, _, _, fx, instrument) = automated_fixture();
        let gain_before = editor.project().track(track_a).unwrap().gain_lane.clone();
        let bal_before = editor
            .project()
            .track(track_a)
            .unwrap()
            .balance_lane
            .clone();
        let mute_before = editor.project().track(track_a).unwrap().mute_lane.clone();
        let sends_before = editor.project().track(track_a).unwrap().send_lanes.clone();
        let fx_before = editor.project().device(fx).unwrap().automation().to_vec();
        let inst_before = editor
            .project()
            .device(instrument)
            .unwrap()
            .automation()
            .to_vec();

        let assert_automation_unchanged = |p: &Project| {
            assert_eq!(p.track(track_a).unwrap().gain_lane, gain_before);
            assert_eq!(p.track(track_a).unwrap().balance_lane, bal_before);
            assert_eq!(p.track(track_a).unwrap().mute_lane, mute_before);
            assert_eq!(p.track(track_a).unwrap().send_lanes, sends_before);
            assert_eq!(p.device(fx).unwrap().automation(), fx_before.as_slice());
            assert_eq!(
                p.device(instrument).unwrap().automation(),
                inst_before.as_slice()
            );
        };

        let range = TimeRange::new(vec![track_a], 0, 2 * BEAT_FRAMES).unwrap();
        let clipboard = Arc::new(editor.project().capture_time_range(&range).unwrap());

        // 1. Locked duplicate (`CopyTimeRangeTo`)
        editor
            .execute(
                Command::CopyTimeRangeTo {
                    range: range.clone(),
                    track: track_a,
                    frame: 2 * BEAT_FRAMES,
                }
                .with_locked_automation(true),
            )
            .unwrap();
        assert_eq!(
            editor.project().track(track_a).unwrap().midi_clips().len(),
            2
        );
        assert_automation_unchanged(editor.project());

        // 2. Locked delete (`DeleteTimeRange`)
        editor
            .execute(
                Command::DeleteTimeRange {
                    range: TimeRange::new(vec![track_a], 2 * BEAT_FRAMES, 4 * BEAT_FRAMES).unwrap(),
                }
                .with_locked_automation(true),
            )
            .unwrap();
        assert_eq!(
            editor.project().track(track_a).unwrap().midi_clips().len(),
            1
        );
        assert_automation_unchanged(editor.project());

        // 3. Locked move (`MoveTimeRange`)
        editor
            .execute(
                Command::MoveTimeRange {
                    range: range.clone(),
                    track: track_a,
                    frame: 2 * BEAT_FRAMES,
                }
                .with_locked_automation(true),
            )
            .unwrap();
        assert_eq!(
            editor.project().track(track_a).unwrap().midi_clips()[0].start(),
            beat(2)
        );
        assert_automation_unchanged(editor.project());

        // 4. Locked insert (`InsertTimeRange`)
        editor
            .execute(
                Command::InsertTimeRange {
                    clipboard: Arc::clone(&clipboard),
                    track: track_a,
                    frame: 0,
                }
                .with_locked_automation(true),
            )
            .unwrap();
        assert_eq!(
            editor.project().track(track_a).unwrap().midi_clips().len(),
            2
        );
        assert_automation_unchanged(editor.project());

        // 5. Locked tiled fill (`PasteTimeRangeInto`)
        editor
            .execute(
                Command::PasteTimeRangeInto {
                    clipboard,
                    target: TimeRange::new(vec![track_a], 4 * BEAT_FRAMES, 9 * BEAT_FRAMES)
                        .unwrap(),
                }
                .with_locked_automation(true),
            )
            .unwrap();
        assert_automation_unchanged(editor.project());

        // Undo works cleanly on locked commands.
        assert!(editor.undo());
        assert_automation_unchanged(editor.project());
    }

    #[test]
    fn overlapping_move_and_cross_track_touch_paste_preserve_invariants() {
        let (mut editor, track_a, track_b, _, _, _) = automated_fixture();
        // Give track_b its own GainTouchSpan with the SAME recording_epoch=1 but a DIFFERENT context.
        editor
            .execute(Command::SpliceGainTouch {
                track: track_b,
                expected_epoch: 0,
                span: touch_span(beat(4), beat(5), 0.5, 1, 99),
            })
            .unwrap();

        // Cross-track paste from track_a into track_b at beat 0 must remap the conflicting epoch cleanly.
        let src_range = TimeRange::new(vec![track_a], 0, 2 * BEAT_FRAMES).unwrap();
        let clipboard = Arc::new(editor.project().capture_time_range(&src_range).unwrap());
        editor
            .execute(Command::PasteTimeRange {
                clipboard,
                track: track_b,
                frame: 0,
            })
            .unwrap();
        let lane_b = &editor.project().track(track_b).unwrap().gain_lane;
        assert_eq!(lane_b.spans().len(), 2);
        assert_ne!(
            lane_b.spans()[0].context.recording_epoch,
            lane_b.spans()[1].context.recording_epoch
        );
        assert!((eval_gain(editor.project(), track_b, half_beat(1)) - 1.25).abs() < 1e-4);
        assert!((eval_gain(editor.project(), track_b, half_beat(9)) - 0.5).abs() < 1e-4);

        // Overlapping same-track MoveTimeRange: move [0, 2) -> [1, 3) on track_a.
        editor
            .execute(Command::MoveTimeRange {
                range: src_range,
                track: track_a,
                frame: BEAT_FRAMES,
            })
            .unwrap();
        // Original touch span [0, 1) moved to [1, 2); [0, 1) no longer has the touch span.
        assert_eq!(
            editor
                .project()
                .track(track_a)
                .unwrap()
                .gain_lane
                .touch_gain_at(half_beat(1)),
            None
        );
        assert_eq!(
            editor
                .project()
                .track(track_a)
                .unwrap()
                .gain_lane
                .touch_gain_at(half_beat(3)),
            Some(1.25)
        );
    }

    #[test]
    fn insert_time_range_shifts_suffix_and_paste_into_tiles_including_partial_tail() {
        let (mut editor, track_a, _, _, fx, _) = automated_fixture();
        // Capture [0, 2) (ramp 0.2 -> 0.8 on fx and gain base).
        let range = TimeRange::new(vec![track_a], 0, 2 * BEAT_FRAMES).unwrap();
        let clipboard = Arc::new(editor.project().capture_time_range(&range).unwrap());

        // Insert [0, 2) at beat 1 -> suffix [1, 2) shifts to [3, 4), gap [1, 3) gets captured ramp!
        editor
            .execute(Command::InsertTimeRange {
                clipboard: Arc::clone(&clipboard),
                track: track_a,
                frame: BEAT_FRAMES,
            })
            .unwrap();
        let p = editor.project();
        // At beat 2 (midpoint of inserted [1, 3)), fx ramp 0.2 -> 0.8 evaluates to 0.5.
        assert!((eval_device(p, fx, beat(2)) - 0.5).abs() < 1e-3);
        // At beat 3.5 (shifted original beat 1.5), fx ramp 0.2 -> 0.8 evaluates to 0.65.
        assert!((eval_device(p, fx, half_beat(7)) - 0.65).abs() < 1e-3);

        // Tile [0, 2) into [4, 9) (2.5 tiles: [4,6), [6,8), partial [8,9)).
        editor
            .execute(Command::PasteTimeRangeInto {
                clipboard,
                target: TimeRange::new(vec![track_a], 4 * BEAT_FRAMES, 9 * BEAT_FRAMES).unwrap(),
            })
            .unwrap();
        let p = editor.project();
        assert!((eval_device(p, fx, beat(5)) - 0.5).abs() < 1e-3);
        assert!((eval_device(p, fx, beat(7)) - 0.5).abs() < 1e-3);
        // Partial tail [8, 9) carries the first half [0, 1) of 0.2 -> 0.8 (value at 8.5 is 0.35).
        assert!((eval_device(p, fx, half_beat(17)) - 0.35).abs() < 1e-3);
    }

    #[test]
    fn paste_clips_into_succeeds_on_automated_track_without_disturbing_automation() {
        let (mut editor, track_a, _, _, fx, _) = automated_fixture();
        let clip_id = editor.project().track(track_a).unwrap().midi_clips()[0].id();
        let clip_cb = Arc::new(editor.project().capture_clips(&[clip_id]).unwrap());
        let gain_before = editor.project().track(track_a).unwrap().gain_lane.clone();
        let fx_before = editor.project().device(fx).unwrap().automation().to_vec();

        editor
            .execute(Command::PasteClipsInto {
                clipboard: clip_cb,
                target: TimeRange::new(vec![track_a], 2 * BEAT_FRAMES, 6 * BEAT_FRAMES).unwrap(),
            })
            .unwrap();
        assert_eq!(
            editor.project().track(track_a).unwrap().gain_lane,
            gain_before
        );
        assert_eq!(
            editor.project().device(fx).unwrap().automation(),
            fx_before.as_slice()
        );
        assert_eq!(
            editor.project().track(track_a).unwrap().midi_clips().len(),
            3
        );
    }
}
