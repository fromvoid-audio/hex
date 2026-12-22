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

struct Group {
    owner: Owner,
    section: crate::DeviceChainSection,
    parent: Option<DeviceId>,
    roots: Vec<DeviceId>,
}

fn plan_group(project: &Project, selected: &crate::DeviceSelectionIds) -> Result<Group, Invalid> {
    let ids = selected.ids();
    let (owner, _) = locate(project, *ids.first().ok_or(Invalid("select an effect"))?)?;
    let chain = devices(project, owner);
    let first = chain
        .iter()
        .position(|d| ids.contains(&d.id()))
        .ok_or(Invalid("device is missing"))?;
    let parent = chain[first].parent();
    let split = out_section_start(project, owner);
    let gap = match owner {
        Owner::Track(i) => project.tracks[i].instrument_position,
        _ => None,
    };
    let mut roots = Vec::new();
    let mut end = first;
    let mut found = 0;
    for (index, device) in chain.iter().enumerate().skip(first) {
        if !ids.contains(&device.id()) {
            continue;
        }
        found += 1;
        if index < end {
            continue;
        }
        if device.parent() != parent
            || (index < split) != (first < split)
            || gap.is_some_and(|g| first < g && index >= g)
        {
            return Err(Invalid("select sibling effects in one chain section"));
        }
        roots.push(device.id());
        end = crate::device_inventory::serial_unit_span(chain, index)?.end;
    }
    if found != ids.len() {
        return Err(Invalid("select effects from one chain"));
    }
    let section = if first < split {
        crate::DeviceChainSection::Main
    } else {
        crate::DeviceChainSection::Out
    };
    Ok(Group {
        owner,
        section,
        parent,
        roots,
    })
}

impl Project {
    /// Whether these IDs describe whole sibling units in a single effect section.
    /// Final insertion still checks depth, capacity and provider admission.
    pub fn can_group_devices(&self, selected: &crate::DeviceSelectionIds) -> bool {
        plan_group(self, selected).is_ok()
    }
}

pub(super) fn group(
    project: &mut Project,
    selected: &crate::DeviceSelectionIds,
    state: hex_lattice_contract::NativeDeviceState,
) -> Result<crate::Created, Invalid> {
    let Group {
        owner,
        section,
        parent,
        roots,
    } = plan_group(project, selected)?;
    let command = crate::DeviceCommand::InsertDeviceInSection {
        owner: chain_owner(project, owner),
        section,
        before: roots.first().copied(),
        state,
    };
    let crate::Created::Device(id) = project.apply(command.into())? else {
        return Err(Invalid("container insertion returned an invalid result"));
    };
    let wrapper = devices_mut(project, owner)
        .iter_mut()
        .find(|d| d.id() == id)
        .ok_or(Invalid("inserted container is missing"))?;
    wrapper.parent = parent;
    for root in roots {
        apply(project, root, Some(id))?;
    }
    Ok(crate::Created::Device(id))
}

#[cfg(test)]
#[path = "device_unit_parent_tests.rs"]
mod tests;
