//! Singleton Main metadata; provider class admission stays in prepared effect compilation.
use crate::{Created, Device, DeviceChainSection, DeviceCommand, DeviceId, Invalid, Project};

pub(crate) fn apply(project: &mut Project, command: DeviceCommand) -> Result<Created, Invalid> {
    match command {
        DeviceCommand::InsertMainDevice { before, state } => {
            let section = before
                .and_then(|id| project.device_section(crate::DeviceChainOwner::Main, id))
                .unwrap_or(DeviceChainSection::Main);
            insert_in_section(project, section, before, state)
        }
        DeviceCommand::ReplaceMainDevice { replacing, state } => {
            let index = project
                .main_devices
                .iter()
                .position(|device| device.id == replacing && device.parent.is_none())
                .ok_or(Invalid("main device replacement target changed"))?;
            if crate::device_inventory::serial_unit_span(&project.main_devices, index)?.len() != 1 {
                return Err(Invalid("main device replacement requires a single effect"));
            }
            let id = DeviceId(project.allocate_id()?);
            project.main_devices[index] = Device::fresh_serial_leaf(id, state);
            Ok(Created::Device(id))
        }
        DeviceCommand::MoveMainDevice { device, before } => {
            let section = before
                .and_then(|id| project.device_section(crate::DeviceChainOwner::Main, id))
                .unwrap_or(DeviceChainSection::Main);
            move_in_section(project, device, section, before)
        }
        _ => Err(Invalid("not a main device command")),
    }
}

pub(crate) fn insert_in_section(
    project: &mut Project,
    section: DeviceChainSection,
    before: Option<DeviceId>,
    state: hex_lattice_contract::NativeDeviceState,
) -> Result<Created, Invalid> {
    if project.main_devices.len() >= crate::MAX_DEVICES_PER_TRACK {
        return Err(Invalid("main device limit reached"));
    }
    if crate::returns::device_count(project)? >= crate::MAX_DEVICES {
        return Err(Invalid("project device limit reached"));
    }
    let index = anchor_in_section(project, section, before)?;
    let id = DeviceId(project.allocate_id()?);
    project
        .main_devices
        .insert(index, Device::fresh_serial_leaf(id, state));
    if section == DeviceChainSection::Out {
        project.main_out_device_count = project
            .main_out_device_count
            .checked_add(1)
            .ok_or(Invalid("out section device count overflow"))?;
    }
    Ok(Created::Device(id))
}

pub(crate) fn move_in_section(
    project: &mut Project,
    device: DeviceId,
    section: DeviceChainSection,
    before: Option<DeviceId>,
) -> Result<Created, Invalid> {
    let source = project
        .main_devices
        .iter()
        .position(|item| item.id == device)
        .ok_or(Invalid("main device no longer exists"))?;
    let split = project.main_out_section_start();
    let destination = anchor_in_section(project, section, before)?;
    let span = crate::device_inventory::serial_unit_span(&project.main_devices, source)?;
    let source_section = if span.start >= split {
        DeviceChainSection::Out
    } else {
        DeviceChainSection::Main
    };
    let count = span.len();
    if span.contains(&destination) && source_section == section {
        return Ok(Created::None);
    }
    crate::device::move_serial_unit(&mut project.main_devices, source, destination)?;
    if source_section != section {
        match section {
            DeviceChainSection::Out => {
                project.main_out_device_count = project
                    .main_out_device_count
                    .checked_add(count)
                    .ok_or(Invalid("out section device count overflow"))?;
            }
            DeviceChainSection::Main => {
                project.main_out_device_count = project
                    .main_out_device_count
                    .checked_sub(count)
                    .ok_or(Invalid("out section device count underflow"))?;
            }
        }
    }
    Ok(Created::None)
}

fn anchor_in_section(
    project: &Project,
    section: DeviceChainSection,
    before: Option<DeviceId>,
) -> Result<usize, Invalid> {
    let split = project.main_out_section_start();
    match before {
        Some(id) => {
            let index = project
                .main_devices
                .iter()
                .position(|item| item.id == id)
                .ok_or(Invalid("main device insertion anchor no longer exists"))?;
            let anchor_section = if index >= split {
                DeviceChainSection::Out
            } else {
                DeviceChainSection::Main
            };
            if anchor_section != section {
                return Err(Invalid(
                    "main device insertion anchor belongs to another section",
                ));
            }
            Ok(index)
        }
        None => Ok(match section {
            DeviceChainSection::Main => split,
            DeviceChainSection::Out => project.main_devices.len(),
        }),
    }
}

#[cfg(test)]
mod tests;
