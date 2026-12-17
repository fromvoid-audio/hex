//! Exact running history for a single top-level native track effect.
use super::{GraphEditOperation, hosted_replacement_history::without_effect};
use hex_project::{
    Command, Device, DeviceCommand, DeviceId, Editor, Invalid, Project, StagedProjectHistory,
    TrackId,
};

struct Slot {
    device: DeviceId,
    track: TrackId,
    before: Option<DeviceId>,
}

// Find the first extra slot on one direct track. Slot identity alone cannot
// establish a history operation: stage verifies the complete normalized edit.
fn added_slot(before: &Project, after: &Project) -> Option<Slot> {
    let (old, new) = before
        .tracks()
        .iter()
        .zip(after.tracks())
        .find(|(old, new)| {
            old.id() == new.id() && old.devices().len().checked_add(1) == Some(new.devices().len())
        })?;
    if new.is_group()
        || new.parent_group().is_some()
        || new.instrument().is_some()
        || new.source_id().is_some()
    {
        return None;
    }
    let index = old
        .devices()
        .iter()
        .zip(new.devices())
        .take_while(|(a, b)| a.id() == b.id())
        .count();
    let device = new.devices().get(index)?;
    let next = new.devices().get(index + 1);
    if device.parent().is_some()
        || next.is_some_and(|d| d.parent() == Some(device.id()))
        || device.state().type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID
    {
        return None;
    }
    Some(Slot {
        device: device.id(),
        track: new.id(),
        before: next.map(Device::id),
    })
}

pub(super) fn stage(
    editor: &mut Editor,
    redo: bool,
) -> Result<Option<(StagedProjectHistory, GraphEditOperation)>, Invalid> {
    let Some((removed, added)) = editor.inspect_history(redo, |before, after| {
        (added_slot(after, before), added_slot(before, after))
    }) else {
        return Ok(None);
    };
    if removed.is_none() && added.is_none() {
        return Ok(None);
    }
    let Some(edge) = editor.stage_history(redo)? else {
        return Ok(None);
    };
    let current = editor.project();
    let target = edge.project();
    let operation = match (removed, added) {
        (Some(old), Some(new)) if old.device == new.device => {
            let command = Command::from(DeviceCommand::MoveDevice {
                device: new.device,
                track: new.track,
                before: new.before,
            });
            if !current
                .preview_command(command)
                .is_ok_and(|(moved, _)| moved == *target)
            {
                return Ok(None);
            }
            GraphEditOperation::MoveDevice
        }
        (Some(old), None) if without_effect(current, old.device).as_ref() == Some(target) => {
            GraphEditOperation::RemoveDevice
        }
        (None, Some(new)) if without_effect(target, new.device).as_ref() == Some(current) => {
            GraphEditOperation::InsertDevice
        }
        _ => return Ok(None),
    };
    Ok(Some((edge, operation)))
}
