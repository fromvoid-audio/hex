//! Atomic same-owner serial membership edits; runtime admission stays external.
use crate::{Device, DeviceId, Invalid, Project};

// Indices are resolved from this candidate's inventories and never cross edits.
#[derive(Clone, Copy)]
enum Owner {
    Track(usize),
    Return(usize),
    Main,
}
fn locate(project: &Project, device: DeviceId) -> Result<(Owner, usize), Invalid> {
    for (track, item) in project.tracks.iter().enumerate() {
        if let Some(index) = item.devices.iter().position(|item| item.id() == device) {
            return Ok((Owner::Track(track), index));
        }
    }
    for (track, item) in project.returns.iter().enumerate() {
        if let Some(index) = item.devices.iter().position(|item| item.id() == device) {
            return Ok((Owner::Return(track), index));
        }
    }
    project
        .main_devices
        .iter()
        .position(|item| item.id() == device)
        .map(|index| (Owner::Main, index))
        .ok_or(Invalid("device is not in an editable effect chain"))
}
fn devices(project: &Project, owner: Owner) -> &[Device] {
    match owner {
        Owner::Track(index) => &project.tracks[index].devices,
        Owner::Return(index) => &project.returns[index].devices,
        Owner::Main => &project.main_devices,
    }
}
fn devices_mut(project: &mut Project, owner: Owner) -> &mut [Device] {
    match owner {
        Owner::Track(index) => &mut project.tracks[index].devices,
        Owner::Return(index) => &mut project.returns[index].devices,
        Owner::Main => &mut project.main_devices,
    }
}
fn out_section_start(project: &Project, owner: Owner) -> usize {
    match owner {
        Owner::Track(index) => project.tracks[index].out_section_start(),
        Owner::Return(index) => project.returns[index].out_section_start(),
        Owner::Main => project.main_out_section_start(),
    }
}
fn out_device_count_mut(project: &mut Project, owner: Owner) -> &mut usize {
    match owner {
        Owner::Track(index) => &mut project.tracks[index].out_device_count,
        Owner::Return(index) => &mut project.returns[index].out_device_count,
        Owner::Main => &mut project.main_out_device_count,
    }
}
fn chain_owner(project: &Project, owner: Owner) -> crate::DeviceChainOwner {
    match owner {
        Owner::Track(index) => crate::DeviceChainOwner::Track(project.tracks[index].id),
        Owner::Return(index) => crate::DeviceChainOwner::Return(project.returns[index].id),
        Owner::Main => crate::DeviceChainOwner::Main,
    }
}

pub(super) fn apply(
    project: &mut Project,
    device: DeviceId,
    parent: Option<DeviceId>,
) -> Result<(), Invalid> {
    if let Some(source) = project.source_owning_device(device) {
        return project.reparent_source_device(source, device, parent);
    }
    let (owner, index) = locate(project, device)?;
    let chain = devices(project, owner);
    if chain[index].parent() == parent {
        return Ok(());
    }
    let span = crate::device_inventory::serial_unit_span(chain, index)?;
    let target = if let Some(parent) = parent {
        let target = chain
            .iter()
            .position(|item| item.id() == parent)
            .ok_or(Invalid(
                "serial parent must belong to the same effect chain",
            ))?;
        if span.contains(&target) {
            return Err(Invalid("a device cannot contain itself or an ancestor"));
        }
        target
    } else {
        chain
            .get(..=index)
            .and_then(|prefix| prefix.iter().rposition(|item| item.parent().is_none()))
            .ok_or(Invalid("serial root no longer exists"))?
    };
    let split = out_section_start(project, owner);
    let source_section = if span.start >= split {
        crate::DeviceChainSection::Out
    } else {
        crate::DeviceChainSection::Main
    };
    let target_section = if target >= split {
        crate::DeviceChainSection::Out
    } else {
        crate::DeviceChainSection::Main
    };
    let count = span.len();
    let destination = crate::device_inventory::serial_unit_span(chain, target)?.end;
    match owner {
        Owner::Track(track) => {
            // Appending a child to a unit ending at the instrument still belongs
            // before that slot, even though the local effect index is identical.
            let before_instrument = target_section == crate::DeviceChainSection::Main
                && project.tracks[track]
                    .instrument_position
                    .is_some_and(|gap| target < gap);
            super::move_local_unit(
                &mut project.tracks[track],
                index,
                destination,
                before_instrument,
                target_section,
            )?;
        }
        _ => {
            super::move_serial_unit(devices_mut(project, owner), index, destination)?;
            if source_section != target_section {
                let out_count = out_device_count_mut(project, owner);
                match target_section {
                    crate::DeviceChainSection::Out => {
                        *out_count = out_count
                            .checked_add(count)
                            .ok_or(Invalid("out section device count overflow"))?;
                    }
                    crate::DeviceChainSection::Main => {
                        *out_count = out_count
                            .checked_sub(count)
                            .ok_or(Invalid("out section device count underflow"))?;
                    }
                }
            }
        }
    }
    let moved = devices_mut(project, owner)
        .iter_mut()
        .find(|item| item.id() == device)
        .ok_or(Invalid("moving device no longer exists"))?;
    moved.parent = parent;
    // The existing history candidate validates preorder/depth/slot boundaries
    // before preparation. Any refusal leaves canonical state and history intact.
    Ok(())
}

pub(super) fn insert(
    project: &mut Project,
    parent: DeviceId,
    state: hex_lattice_contract::NativeDeviceState,
) -> Result<crate::Created, Invalid> {
    if let Some(source) = project.source_owning_device(parent) {
        return project.insert_source_child(source, parent, state);
    }
    let (owner, index) = locate(project, parent)?;
    let split = out_section_start(project, owner);
    let parent_section = if index >= split {
        crate::DeviceChainSection::Out
    } else {
        crate::DeviceChainSection::Main
    };
    let chain = devices(project, owner);
    let end = crate::device_inventory::serial_unit_span(chain, index)?.end;
    let before = if parent_section == crate::DeviceChainSection::Main && end == split {
        if let Owner::Track(track_idx) = owner
            && project.tracks[track_idx].instrument_position == Some(end)
        {
            project.tracks[track_idx].instrument().map(Device::id)
        } else {
            None
        }
    } else if let Owner::Track(track_idx) = owner
        && parent_section == crate::DeviceChainSection::Main
        && project.tracks[track_idx].instrument_position == Some(end)
    {
        project.tracks[track_idx].instrument().map(Device::id)
    } else {
        chain.get(end).map(Device::id)
    };
    let command = crate::Command::from(crate::DeviceCommand::InsertDeviceInSection {
        owner: chain_owner(project, owner),
        section: parent_section,
        before,
        state,
    });
    let crate::Created::Device(id) = project.apply(command)? else {
        return Err(Invalid(
            "nested device insertion returned an invalid result",
        ));
    };
    apply(project, id, Some(parent))?;
    Ok(crate::Created::Device(id))
}

#[cfg(test)]
#[path = "device_unit_parent_tests.rs"]
mod tests;
