//! Bound `NativeSource` device automation helpers, deduplicated per `SourceId`
//! so shared sources referenced by multiple tracks in a range edit are
//! transformed exactly once.
use super::track_devices::{
    CapturedDeviceLane, capture_device_automation, clear_device_automation,
    insert_gap_device_automation, overwrite_device_automation,
};
use crate::{BeatTime, DeviceId, Invalid, Project, SourceId};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn capture_native_source_automation(
    project: &Project,
    source_id: Option<SourceId>,
    start: BeatTime,
    end: BeatTime,
    out: &mut BTreeMap<DeviceId, Vec<CapturedDeviceLane>>,
) -> Result<(), Invalid> {
    if let Some(source_id) = source_id
        && let Some(source) = project.native_source(source_id)
    {
        for device in source.devices() {
            capture_device_automation(device.id(), device.automation(), start, end, out)?;
        }
    }
    Ok(())
}

pub(super) fn clear_native_source_automation(
    project: &mut Project,
    source_id: Option<SourceId>,
    start: BeatTime,
    end: BeatTime,
    seen_sources: &mut BTreeSet<SourceId>,
) -> Result<(), Invalid> {
    if let Some(source_id) = source_id
        && seen_sources.insert(source_id)
    {
        project.edit_native_source_devices(source_id, |device| {
            clear_device_automation(&mut device.automation, start, end)
        })?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct OverwriteTarget {
    pub(super) same_track: bool,
    pub(super) src_len_raw: u64,
    pub(super) dst_start: BeatTime,
    pub(super) dst_end: BeatTime,
}

pub(super) fn overwrite_native_source_automation(
    project: &mut Project,
    source_id: Option<SourceId>,
    captured_devices: &BTreeMap<DeviceId, Vec<CapturedDeviceLane>>,
    target: OverwriteTarget,
    seen_sources: &mut BTreeSet<SourceId>,
) -> Result<(), Invalid> {
    if let Some(source_id) = source_id
        && seen_sources.insert(source_id)
    {
        project.edit_native_source_devices(source_id, |device| {
            overwrite_device_automation(
                &mut device.automation,
                captured_devices.get(&device.id),
                target.same_track,
                target.src_len_raw,
                target.dst_start,
                target.dst_end,
            )
        })?;
    }
    Ok(())
}

pub(super) fn insert_gap_native_source_automation(
    project: &mut Project,
    source_id: Option<SourceId>,
    at_beat: BeatTime,
    gap_raw: u64,
    seen_sources: &mut BTreeSet<SourceId>,
) -> Result<(), Invalid> {
    if let Some(source_id) = source_id
        && seen_sources.insert(source_id)
    {
        project.edit_native_source_devices(source_id, |device| {
            insert_gap_device_automation(&mut device.automation, at_beat, gap_raw)
        })?;
    }
    Ok(())
}
