//! Canonical device command dispatch, insertion, and replacement.
use super::reorder::{locate_device, move_device, move_track_device, reorder_selection_in_section};
use super::*;

pub(crate) fn apply(
    project: &mut Project,
    command: DeviceCommand,
) -> Result<crate::Created, Invalid> {
    match command {
        DeviceCommand::InsertDevice {
            track,
            before,
            state,
        } => {
            let section = before
                .and_then(|anchor| project.track(track).and_then(|t| t.device_section(anchor)))
                .unwrap_or(crate::DeviceChainSection::Main);
            let id = insert_in_section(project, track, section, before, state)?;
            Ok(crate::Created::Device(id))
        }
        DeviceCommand::InsertDeviceInSection {
            owner,
            section,
            before,
            state,
        } => match owner {
            crate::DeviceChainOwner::Track(track) => {
                let id = insert_in_section(project, track, section, before, state)?;
                Ok(crate::Created::Device(id))
            }
            crate::DeviceChainOwner::Main => {
                crate::main_devices::insert_in_section(project, section, before, state)
            }
            crate::DeviceChainOwner::Return(return_track) => {
                crate::returns::insert_return_device_in_section(
                    project,
                    return_track,
                    section,
                    before,
                    state,
                )
            }
        },
        DeviceCommand::ReplaceTrackDevice {
            track,
            replacing,
            state,
        } => {
            let target = project
                .track(track)
                .filter(|target| !target.is_group())
                .ok_or(Invalid("effect replacement requires an ordinary track"))?;
            let index = target
                .devices
                .iter()
                .position(|device| device.id == replacing && device.parent.is_none())
                .ok_or(Invalid("track effect replacement target changed"))?;
            if crate::device_inventory::serial_unit_span(&target.devices, index)?.len() != 1 {
                return Err(Invalid("track effect replacement requires a single effect"));
            }
            let id = DeviceId(project.allocate_id()?);
            project.track_mut(track)?.devices[index] = Device::fresh_serial_leaf(id, state);
            Ok(crate::Created::Device(id))
        }
        DeviceCommand::InsertMidiProcessor { track, state } => {
            let id = insert_midi_processor(project, track, state)?;
            Ok(crate::Created::Device(id))
        }
        DeviceCommand::RemoveMidiProcessor { track } => {
            let target = project
                .track(track)
                .ok_or(Invalid("track no longer exists"))?;
            if target.midi_processors.is_empty() {
                return Err(Invalid("midi processor slot is already empty"));
            }
            project.track_mut(track)?.midi_processors.remove(0);
            Ok(crate::Created::None)
        }
        DeviceCommand::ReplaceTrackMidiProcessor {
            track,
            replacing,
            state,
        } => {
            let target = project
                .track(track)
                .filter(|target| !target.is_group())
                .ok_or(Invalid(
                    "midi processor replacement requires an ordinary track",
                ))?;
            let index = target
                .midi_processors
                .iter()
                .position(|device| device.id == replacing)
                .ok_or(Invalid("midi processor replacement target changed"))?;
            let id = DeviceId(project.allocate_id()?);
            project.track_mut(track)?.midi_processors[index] = Device::fresh_serial_leaf(id, state);
            Ok(crate::Created::Device(id))
        }
        DeviceCommand::InsertInstrument { track, state } => {
            let id = insert_instrument(project, track, state)?;
            Ok(crate::Created::Device(id))
        }
        DeviceCommand::RemoveInstrument { track } => {
            if project
                .track(track)
                .ok_or(Invalid("track no longer exists"))?
                .instrument
                .is_none()
            {
                return Err(Invalid("instrument slot is already empty"));
            }
            project.bind_track_source(track, None)?;
            Ok(crate::Created::None)
        }
        DeviceCommand::ReplaceTrackInstrument {
            track,
            replacing,
            state,
        } => {
            let target = project
                .track(track)
                .ok_or(Invalid("instrument destination no longer exists"))?;
            if !target.receives_source_audio()
                || target.instrument().map(Device::id) != Some(replacing)
            {
                return Err(Invalid("instrument replacement target changed"));
            }
            let source = target
                .source_id()
                .ok_or(Invalid("instrument source missing"))?;
            let id = DeviceId(project.allocate_id()?);
            project.replace_source_instrument(source, id, state)?;
            project.track_mut(track)?.instrument_position = Some(0);
            Ok(crate::Created::Device(id))
        }
        DeviceCommand::RemoveDevice(id) => {
            if let Some(source) = project.source_owning_device(id) {
                project.remove_source_device(source, id)?;
                return Ok(crate::Created::None);
            }
            if let Some((track, index)) =
                project.tracks.iter().enumerate().find_map(|(t, track)| {
                    track
                        .midi_processors
                        .iter()
                        .position(|d| d.id == id)
                        .map(|idx| (t, idx))
                })
            {
                project.tracks[track].midi_processors.remove(index);
                return Ok(crate::Created::None);
            }
            if let Ok((track, index)) = locate_device(project, id) {
                let split = project.tracks[track].out_section_start();
                let span = crate::device_inventory::serial_unit_span(
                    &project.tracks[track].devices,
                    index,
                )?;
                let removed = span.len();
                let in_out = span.start >= split;
                drop(project.tracks[track].devices.drain(span));
                if in_out {
                    project.tracks[track].out_device_count = project.tracks[track]
                        .out_device_count
                        .saturating_sub(removed);
                }
                if project.tracks[track]
                    .instrument_position
                    .is_some_and(|position| index < position)
                {
                    project.tracks[track].instrument_position = project.tracks[track]
                        .instrument_position
                        .and_then(|position| position.checked_sub(removed));
                }
            } else if let Some((track, index)) =
                project
                    .returns
                    .iter()
                    .enumerate()
                    .find_map(|(track, item)| {
                        item.devices
                            .iter()
                            .position(|device| device.id == id)
                            .map(|index| (track, index))
                    })
            {
                let split = project.returns[track].out_section_start();
                let span = crate::device_inventory::serial_unit_span(
                    &project.returns[track].devices,
                    index,
                )?;
                let removed = span.len();
                let in_out = span.start >= split;
                drop(project.returns[track].devices.drain(span));
                if in_out {
                    project.returns[track].out_device_count = project.returns[track]
                        .out_device_count
                        .saturating_sub(removed);
                }
            } else if let Some(index) = project
                .main_devices
                .iter()
                .position(|device| device.id == id)
            {
                let split = project.main_out_section_start();
                let span = crate::device_inventory::serial_unit_span(&project.main_devices, index)?;
                let removed = span.len();
                let in_out = span.start >= split;
                drop(project.main_devices.drain(span));
                if in_out {
                    project.main_out_device_count =
                        project.main_out_device_count.saturating_sub(removed);
                }
            } else {
                return Err(Invalid("device no longer exists"));
            }
            Ok(crate::Created::None)
        }
        DeviceCommand::MoveDevice {
            device,
            track,
            before,
        } => {
            move_device(project, device, track, before)?;
            Ok(crate::Created::None)
        }
        DeviceCommand::MoveTrackDevice {
            device,
            track,
            before,
        } => {
            move_track_device(project, device, None, track, before)?;
            Ok(crate::Created::None)
        }
        DeviceCommand::MoveTrackDevices {
            source,
            selected,
            destination,
        } => {
            let order = project.track_device_move_order(source, &selected, destination)?;
            for device in order.into_iter().flatten() {
                move_track_device(project, device, Some(source), destination, None)?;
            }
            Ok(crate::Created::None)
        }
        DeviceCommand::ReorderDevices {
            owner,
            selected,
            before,
        } => {
            let section = before
                .and_then(|anchor| project.device_section(owner, anchor))
                .unwrap_or(crate::DeviceChainSection::Main);
            reorder_selection_in_section(project, owner, section, &selected, before)?;
            Ok(crate::Created::None)
        }
        DeviceCommand::ReorderDevicesInSection {
            owner,
            section,
            selected,
            before,
        } => {
            reorder_selection_in_section(project, owner, section, &selected, before)?;
            Ok(crate::Created::None)
        }
        DeviceCommand::InsertNestedDevice { parent, state } => {
            unit_parent::insert(project, parent, state)
        }
        DeviceCommand::MoveNativeSourceDevice {
            source,
            device,
            before,
        } => {
            project.move_source_device(source, device, before)?;
            Ok(crate::Created::None)
        }
        DeviceCommand::GroupDevices { selected, state } => {
            unit_parent::group(project, &selected, state)
        }
        DeviceCommand::ReparentDevice { device, parent } => {
            unit_parent::apply(project, device, parent)?;
            Ok(crate::Created::None)
        }
        DeviceCommand::ReplaceDeviceState { device, state } => {
            project.edit_device(device, |d| d.replace_state(state))?;
            Ok(crate::Created::None)
        }
        DeviceCommand::ReplaceDeviceStateWithIdentityReservation {
            automation,
            device,
            expected_state,
            expected_variant,
            state,
            expected_next_id,
            reserved_ids,
        } => {
            if project.next_id != expected_next_id
                || project
                    .device(device)
                    .is_none_or(|entry| entry.active_variant() != expected_variant)
                || project
                    .device(device)
                    .ok_or(Invalid("device no longer exists"))?
                    .state()
                    != &expected_state
            {
                return Err(Invalid(
                    "device changed; retry the edit from its current state",
                ));
            }
            let next = expected_next_id
                .checked_add(reserved_ids)
                .ok_or(Invalid("project identity space exhausted"))?;
            project.edit_device(device, |d| match automation {
                Some(change) => d.replace_state_and_automation(state, change),
                None => d.replace_state(state),
            })?;
            project.next_id = next;
            Ok(crate::Created::None)
        }
        DeviceCommand::CompareDevice {
            device,
            expected,
            action,
        } => {
            project.edit_device(device, |d| d.compare(expected, action))?;
            Ok(crate::Created::None)
        }
        DeviceCommand::ReplaceDeviceComparison {
            device,
            state,
            comparison,
        } => {
            if let Some(value) = &comparison {
                value.validate(&state)?;
            }
            project.edit_device(device, |target| {
                target.validate_automation_provider(&state)?;
                target.state = state;
                target.comparison = comparison;
                Ok(())
            })?;
            Ok(crate::Created::None)
        }
        DeviceCommand::SetDeviceBypass { device, bypassed } => {
            project.edit_device(device, |d| {
                d.bypassed = bypassed;
                if let Some(lane) = d
                    .automation_target_mut(hex_lattice_contract::DeviceAutomationTarget::HostBypass)
                {
                    lane.read_selection = crate::AutomationReadSelection::Base;
                }
                Ok(())
            })?;
            Ok(crate::Created::None)
        }
        DeviceCommand::SetDevicesBypass { devices, bypassed } => {
            if devices.is_empty() {
                return Err(Invalid("at least one device is required"));
            }
            for (index, &device) in devices.iter().enumerate() {
                if devices[..index].contains(&device) {
                    return Err(Invalid("duplicate device in bypass edit"));
                }
                if project.device(device).is_none() {
                    return Err(Invalid("device no longer exists"));
                }
            }
            for device in devices {
                project.edit_device(device, |d| {
                    d.bypassed = bypassed;
                    if let Some(lane) = d.automation_target_mut(
                        hex_lattice_contract::DeviceAutomationTarget::HostBypass,
                    ) {
                        lane.read_selection = crate::AutomationReadSelection::Base;
                    }
                    Ok(())
                })?;
            }
            Ok(crate::Created::None)
        }
        DeviceCommand::ToggleDeviceBypass { device } => {
            project.edit_device(device, |d| {
                d.bypassed = !d.bypassed;
                if let Some(lane) = d
                    .automation_target_mut(hex_lattice_contract::DeviceAutomationTarget::HostBypass)
                {
                    lane.read_selection = crate::AutomationReadSelection::Base;
                }
                Ok(())
            })?;
            Ok(crate::Created::None)
        }
        _ => Err(Invalid("command is not a device edit")),
    }
}

fn insert_midi_processor(
    project: &mut Project,
    track: TrackId,
    state: NativeDeviceState,
) -> Result<DeviceId, Invalid> {
    let target = project
        .tracks
        .iter()
        .find(|candidate| candidate.id == track)
        .ok_or(Invalid("track no longer exists"))?;
    if target.is_group() {
        return Err(Invalid("group tracks cannot host a midi processor"));
    }
    if target.midi_processors.len() >= crate::MAX_MIDI_PROCESSORS_PER_TRACK {
        return Err(Invalid("track midi processor limit reached"));
    }
    let total_devices = crate::returns::device_count(project)?;
    if total_devices >= MAX_DEVICES {
        return Err(Invalid("project device limit reached"));
    }
    let id = DeviceId(project.allocate_id()?);
    project
        .track_mut(track)?
        .midi_processors
        .push(Device::fresh_serial_leaf(id, state));
    Ok(id)
}

fn insert_instrument(
    project: &mut Project,
    track: TrackId,
    state: NativeDeviceState,
) -> Result<DeviceId, Invalid> {
    project.release_borrowed_instrument(track)?;
    let target = project
        .tracks
        .iter()
        .find(|candidate| candidate.id == track)
        .ok_or(Invalid("track no longer exists"))?;
    if target.instrument.is_some() {
        return Err(Invalid("instrument slot is already occupied"));
    }
    let total_devices = crate::returns::device_count(project)?;
    if total_devices >= MAX_DEVICES {
        return Err(Invalid("project device limit reached"));
    }
    let name = target.name.clone();
    let id = DeviceId(project.allocate_id()?);
    let binding = project.register_instrument(
        name,
        Device {
            combined_automation: None,
            modulation: Default::default(),
            parent: None,
            automation: Vec::new(),
            comparison: None,
            id,
            state,
            bypassed: false,
        },
        track,
    )?;
    project.track_mut(track)?.instrument = Some(binding);
    project.track_mut(track)?.instrument_position = Some(0);
    Ok(id)
}

fn insert_in_section(
    project: &mut Project,
    track: TrackId,
    section: crate::DeviceChainSection,
    before: Option<DeviceId>,
    state: NativeDeviceState,
) -> Result<DeviceId, Invalid> {
    let target = project
        .tracks
        .iter()
        .find(|candidate| candidate.id == track)
        .ok_or(Invalid("track no longer exists"))?;
    if target.devices.len() >= MAX_DEVICES_PER_TRACK {
        return Err(Invalid("track device limit reached"));
    }
    let total_devices = crate::returns::device_count(project)?;
    if total_devices >= MAX_DEVICES {
        return Err(Invalid("project device limit reached"));
    }
    let split = target.out_section_start();
    let before_instrument = before.is_some_and(|id| {
        target
            .instrument
            .as_ref()
            .is_some_and(|instrument| instrument.id == id)
    });
    let index = if before_instrument {
        if section == crate::DeviceChainSection::Out {
            return Err(Invalid(
                "device insertion anchor belongs to another section",
            ));
        }
        target
            .instrument_position
            .ok_or(Invalid("instrument position is missing"))?
    } else {
        match before {
            Some(id) => {
                let idx = target
                    .devices
                    .iter()
                    .position(|device| device.id == id)
                    .ok_or(Invalid("device insertion anchor no longer exists"))?;
                let anchor_section = if idx >= split {
                    crate::DeviceChainSection::Out
                } else {
                    crate::DeviceChainSection::Main
                };
                if anchor_section != section {
                    return Err(Invalid(
                        "device insertion anchor belongs to another section",
                    ));
                }
                idx
            }
            None => match section {
                crate::DeviceChainSection::Main => split,
                crate::DeviceChainSection::Out => target.devices.len(),
            },
        }
    };
    let id = DeviceId(project.allocate_id()?);
    let target = project
        .tracks
        .iter_mut()
        .find(|candidate| candidate.id == track)
        .ok_or(Invalid("track no longer exists"))?;
    target.devices.insert(
        index,
        Device {
            combined_automation: None,
            modulation: Default::default(),
            parent: None,
            automation: Vec::new(),
            comparison: None,
            id,
            state,
            bypassed: false,
        },
    );
    if section == crate::DeviceChainSection::Out {
        target.out_device_count = target
            .out_device_count
            .checked_add(1)
            .ok_or(Invalid("out section device count overflow"))?;
    }
    if before_instrument
        || target
            .instrument_position
            .is_some_and(|position| index < position)
    {
        target.instrument_position = Some(
            target
                .instrument_position
                .and_then(|position| position.checked_add(1))
                .ok_or(Invalid("instrument position overflow"))?,
        );
    }
    Ok(id)
}
