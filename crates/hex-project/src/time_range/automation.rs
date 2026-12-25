//! Beat-domain track and device automation transforms for Arrangement
//! time-range edits (`CopyTimeRangeTo`, `DeleteTimeRange`, `MoveTimeRange`,
//! `PasteTimeRange*`, `PasteTimeRangeInto`, `InsertTimeRange*`).
//!
//! Coordinates all four track-scoped automation families, each owned by its
//! dedicated submodule:
//! 1. [`gain`]: Track gain lane (`GainLane`: base envelope + recorded touch spans).
//! 2. [`mixer`]: Track mixer automation (`balance_lane`, `mute_lane`, `send_lanes`).
//! 3. [`track_devices`]: Track-owned device automation (`midi_processor` + serial `devices`).
//! 4. [`native_sources`]: Bound `NativeSource` device automation (deduplicated per `SourceId`).
//!
//! Every function enforces bounded allocation, checked arithmetic, and the
//! owning per-lane and project-wide point/span caps without panicking.

mod gain;
mod mixer;
mod native_sources;
#[cfg(test)]
mod tests;
mod track_devices;

use crate::{
    BeatTime, DeviceId, Invalid, MAX_GAIN_POINTS, MAX_MIXER_AUTOMATION_POINTS, MixerLaneTarget,
    Project, ReturnId, SourceId, TrackId,
};
use gain::{
    CapturedGainLane, capture_gain_lane, clear_gain_lane, insert_gap_gain_lane,
    overwrite_gain_lane, slice_captured_gain_lane,
};
use mixer::{
    CapturedMixerLane, capture_mixer_lane, clear_mixer_lane, insert_gap_mixer_lane,
    overwrite_mixer_lane, overwrite_send_lanes, slice_captured_mixer_lane,
};
use native_sources::{
    OverwriteTarget, capture_native_source_automation, clear_native_source_automation,
    insert_gap_native_source_automation, overwrite_native_source_automation,
};
use std::collections::{BTreeMap, BTreeSet};
use track_devices::{
    CapturedDeviceLane, capture_device_automation, clear_device_automation,
    insert_gap_device_automation, overwrite_device_automation, slice_captured_device_map,
};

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

impl CapturedRowAutomation {
    fn is_empty(&self) -> bool {
        self.gain.base.is_none()
            && self.gain.spans.is_empty()
            && self.balance.is_none()
            && self.mute.is_none()
            && self.sends.is_empty()
            && self.devices.is_empty()
    }
}

/// Hard bound on tiled automation repetitions to prevent unbounded worker CPU
/// loops when pasting short non-empty automation clips into huge time ranges.
const MAX_TILED_AUTOMATION_REPEATS: u64 = 4_096;

/// The source whose automation moves with this track. A group's instrument
/// moves with the group, not with the tracks that play it.
fn own_source(project: &Project, track: TrackId) -> Option<SourceId> {
    project
        .track(track)
        .and_then(crate::Track::source_id)
        .filter(|_| project.group_instrument_owner(track).is_none())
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
            capture_device_automation(device.id(), device.automation(), start, end, &mut devices)?;
        }
        for entry in track.group_device_automation() {
            capture_device_automation(entry.device, &entry.lanes, start, end, &mut devices)?;
        }
        capture_native_source_automation(
            project,
            own_source(project, track_id),
            start,
            end,
            &mut devices,
        )?;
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
        let source_id = own_source(project, track_id);
        {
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
                clear_device_automation(&mut device.automation, start, end)?;
            }
            for entry in &mut track.group_device_automation {
                clear_device_automation(&mut entry.lanes, start, end)?;
            }
            track.prune_group_device_automation();
        }
        clear_native_source_automation(project, source_id, start, end, &mut seen_sources)?;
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
    let all_empty = matched.iter().all(|&(row_index, _)| {
        captured
            .rows
            .get(row_index)
            .is_none_or(CapturedRowAutomation::is_empty)
    });
    if all_empty {
        let Some((dst_start, dst_end)) =
            frame_range_to_beats(project, target_start_frame, target_end_frame)?
        else {
            return Ok(());
        };
        let mut seen_sources = BTreeSet::<SourceId>::new();
        for &(row_index, dst_track) in matched {
            let Some(captured_row) = captured.rows.get(row_index) else {
                continue;
            };
            overwrite_single_row(
                project,
                dst_track,
                captured_row,
                captured.source_beat_len,
                dst_start,
                dst_end,
                &mut seen_sources,
            )?;
        }
        return validate_project_automation_budgets(project);
    }
    let tile_count = (target_end_frame - target_start_frame).div_ceil(clipboard_duration);
    if tile_count > MAX_TILED_AUTOMATION_REPEATS {
        return Err(Invalid("tiled automation repeat limit reached"));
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
        let source_id = own_source(project, track_id);
        {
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
                insert_gap_device_automation(&mut device.automation, at_beat, gap_raw)?;
            }
            for entry in &mut track.group_device_automation {
                insert_gap_device_automation(&mut entry.lanes, at_beat, gap_raw)?;
            }
        }
        insert_gap_native_source_automation(
            project,
            source_id,
            at_beat,
            gap_raw,
            &mut seen_sources,
        )?;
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
    let source_id = own_source(project, track_id);
    let played: BTreeSet<DeviceId> = project
        .group_instrument_owner(track_id)
        .into_iter()
        .flat_map(|group| project.group_devices(group).map(crate::Device::id))
        .collect();
    {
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
                &mut device.automation,
                captured_row.devices.get(&device.id),
                same_track,
                src_len_raw,
                dst_start,
                dst_end,
            )?;
        }
        for &device in captured_row.devices.keys().filter(|id| played.contains(id)) {
            track.group_device_entry(device);
        }
        for entry in &mut track.group_device_automation {
            overwrite_device_automation(
                &mut entry.lanes,
                captured_row.devices.get(&entry.device),
                same_track,
                src_len_raw,
                dst_start,
                dst_end,
            )?;
        }
        track.prune_group_device_automation();
    }
    overwrite_native_source_automation(
        project,
        source_id,
        &captured_row.devices,
        OverwriteTarget {
            same_track,
            src_len_raw,
            dst_start,
            dst_end,
        },
        seen_sources,
    )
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

fn slice_captured_row_prefix(
    row: &CapturedRowAutomation,
    src_len_raw: u64,
    prefix_len_raw: u64,
) -> Result<CapturedRowAutomation, Invalid> {
    let limit = BeatTime::from_raw(prefix_len_raw);
    let gain = slice_captured_gain_lane(&row.gain, src_len_raw, limit)?;
    let balance = row
        .balance
        .as_ref()
        .map(|lane| slice_captured_mixer_lane(lane, src_len_raw, limit))
        .transpose()?;
    let mute = row
        .mute
        .as_ref()
        .map(|lane| slice_captured_mixer_lane(lane, src_len_raw, limit))
        .transpose()?;
    let mut sends = Vec::new();
    for (ret, lane) in &row.sends {
        sends
            .try_reserve(1)
            .map_err(|_| Invalid("could not reserve sliced send automation"))?;
        sends.push((*ret, slice_captured_mixer_lane(lane, src_len_raw, limit)?));
    }
    let devices = slice_captured_device_map(&row.devices, src_len_raw, limit)?;
    Ok(CapturedRowAutomation {
        source_track: row.source_track,
        gain,
        balance,
        mute,
        sends,
        devices,
    })
}
