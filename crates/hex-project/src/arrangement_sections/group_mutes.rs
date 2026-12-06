//! Song-section transforms for group track output mute frame ranges
//! (`group_output_mutes`) across reorder, splice, and clipboard paste.

use super::Invalid;
use crate::{GroupOutputMuteRange, MAX_GROUP_OUTPUT_MUTE_RANGES};
use std::sync::Arc;

fn coalesce_group_mutes(mut raw: Vec<(u64, u64)>) -> Result<Arc<[GroupOutputMuteRange]>, Invalid> {
    raw.retain(|(a, b)| a < b);
    raw.sort_unstable();
    let mut merged: Vec<GroupOutputMuteRange> = Vec::with_capacity(raw.len());
    for (start, end) in raw {
        if let Some(last) = merged.last_mut()
            && start <= last.end()
        {
            *last = GroupOutputMuteRange::new(last.start(), last.end().max(end))?;
        } else {
            if merged.len() >= MAX_GROUP_OUTPUT_MUTE_RANGES {
                return Err(Invalid("group output mute range limit reached"));
            }
            merged.push(GroupOutputMuteRange::new(start, end)?);
        }
    }
    Ok(merged.into())
}

pub(super) fn reorder_group_mutes(
    ranges: &[GroupOutputMuteRange],
    mut edges: [u64; 3],
    map_frame: impl Fn(u64) -> Result<u64, Invalid>,
) -> Result<Arc<[GroupOutputMuteRange]>, Invalid> {
    if ranges.is_empty() {
        return Ok(Default::default());
    }
    edges.sort_unstable();
    let mut out = Vec::with_capacity(ranges.len() * 2);
    for range in ranges {
        let mut cur = range.start();
        let end = range.end();
        for edge in edges {
            if cur < edge && edge < end {
                let dst = map_frame(cur)?;
                let dst_end = dst
                    .checked_add(edge - cur)
                    .ok_or(Invalid("group output mute reorder overflow"))?;
                out.push((dst, dst_end));
                cur = edge;
            }
        }
        if cur < end {
            let dst = map_frame(cur)?;
            let dst_end = dst
                .checked_add(end - cur)
                .ok_or(Invalid("group output mute reorder overflow"))?;
            out.push((dst, dst_end));
        }
    }
    coalesce_group_mutes(out)
}

pub(super) fn splice_group_mutes(
    ranges: &[GroupOutputMuteRange],
    transform: super::splice::Transform,
    start_frame: u64,
    end_frame: u64,
    frame_length: u64,
) -> Result<Arc<[GroupOutputMuteRange]>, Invalid> {
    if ranges.is_empty() {
        return Ok(Default::default());
    }
    let mut out = Vec::with_capacity(ranges.len() * 2);
    for range in ranges {
        let a = range.start();
        let b = range.end();
        match transform {
            super::splice::Transform::Insert { .. } => {
                if b <= start_frame {
                    out.push((a, b));
                } else if a >= start_frame {
                    let na = a
                        .checked_add(frame_length)
                        .ok_or(Invalid("group output mute insert overflow"))?;
                    let nb = b
                        .checked_add(frame_length)
                        .ok_or(Invalid("group output mute insert overflow"))?;
                    out.push((na, nb));
                } else {
                    out.push((a, start_frame));
                    let na = start_frame
                        .checked_add(frame_length)
                        .ok_or(Invalid("group output mute insert overflow"))?;
                    let nb = b
                        .checked_add(frame_length)
                        .ok_or(Invalid("group output mute insert overflow"))?;
                    out.push((na, nb));
                }
            }
            super::splice::Transform::Delete { .. } => {
                if a < start_frame {
                    out.push((a, b.min(start_frame)));
                }
                if b > end_frame {
                    let na = a
                        .max(end_frame)
                        .checked_sub(frame_length)
                        .ok_or(Invalid("group output mute delete underflow"))?;
                    let nb = b
                        .checked_sub(frame_length)
                        .ok_or(Invalid("group output mute delete underflow"))?;
                    out.push((na, nb));
                }
            }
            super::splice::Transform::Duplicate { .. } => {
                if a < end_frame {
                    out.push((a, b.min(end_frame)));
                }
                let copy_a = a.max(start_frame);
                let copy_b = b.min(end_frame);
                if copy_a < copy_b {
                    let na = copy_a
                        .checked_add(frame_length)
                        .ok_or(Invalid("group output mute duplicate overflow"))?;
                    let nb = copy_b
                        .checked_add(frame_length)
                        .ok_or(Invalid("group output mute duplicate overflow"))?;
                    out.push((na, nb));
                }
                if b > end_frame {
                    let na = a
                        .max(end_frame)
                        .checked_add(frame_length)
                        .ok_or(Invalid("group output mute duplicate overflow"))?;
                    let nb = b
                        .checked_add(frame_length)
                        .ok_or(Invalid("group output mute duplicate overflow"))?;
                    out.push((na, nb));
                }
            }
        }
    }
    coalesce_group_mutes(out)
}

pub(super) fn capture_group_mutes(
    ranges: &[GroupOutputMuteRange],
    start_frame: u64,
    end_frame: u64,
) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for range in ranges {
        let a = range.start().max(start_frame);
        let b = range.end().min(end_frame);
        if a < b {
            out.push((a - start_frame, b - start_frame));
        }
    }
    out
}

pub(super) fn paste_group_mutes(
    ranges: &[GroupOutputMuteRange],
    start_frame: u64,
    frame_length: u64,
    captured: &[(u64, u64)],
) -> Result<Arc<[GroupOutputMuteRange]>, Invalid> {
    if ranges.is_empty() && captured.is_empty() {
        return Ok(Default::default());
    }
    let mut out = Vec::with_capacity(ranges.len() + captured.len() + 1);
    for range in ranges {
        let a = range.start();
        let b = range.end();
        if b <= start_frame {
            out.push((a, b));
        } else if a >= start_frame {
            let na = a
                .checked_add(frame_length)
                .ok_or(Invalid("group output mute paste overflow"))?;
            let nb = b
                .checked_add(frame_length)
                .ok_or(Invalid("group output mute paste overflow"))?;
            out.push((na, nb));
        } else {
            out.push((a, start_frame));
            let na = start_frame
                .checked_add(frame_length)
                .ok_or(Invalid("group output mute paste overflow"))?;
            let nb = b
                .checked_add(frame_length)
                .ok_or(Invalid("group output mute paste overflow"))?;
            out.push((na, nb));
        }
    }
    for &(a, b) in captured {
        let na = start_frame
            .checked_add(a)
            .ok_or(Invalid("group output mute paste overflow"))?;
        let nb = start_frame
            .checked_add(b)
            .ok_or(Invalid("group output mute paste overflow"))?;
        out.push((na, nb));
    }
    coalesce_group_mutes(out)
}
