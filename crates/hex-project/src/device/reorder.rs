//! Serial-unit moves, cross-track transfers, and multi-selection device reordering.
use super::*;

pub(super) fn locate_device(project: &Project, id: DeviceId) -> Result<(usize, usize), Invalid> {
    project
        .tracks
        .iter()
        .enumerate()
        .find_map(|(track_index, track)| {
            track
                .devices
                .iter()
                .position(|device| device.id == id)
                .map(|index| (track_index, index))
        })
        .ok_or(Invalid("device no longer exists"))
}
pub(super) fn anchor_index(devices: &[Device], before: Option<DeviceId>) -> Result<usize, Invalid> {
    match before {
        Some(id) => devices
            .iter()
            .position(|device| device.id == id)
            .ok_or(Invalid("device insertion anchor no longer exists")),
        None => Ok(devices.len()),
    }
}

/// Reorder one complete serial unit without allocating or cloning authored state.
/// Both positions refer to the original validated owning chain.
pub(crate) fn move_serial_unit(
    devices: &mut [Device],
    source: usize,
    destination: usize,
) -> Result<(), Invalid> {
    if destination > devices.len() {
        return Err(Invalid("device destination is out of bounds"));
    }
    let span = crate::device_inventory::serial_unit_span(devices, source)?;
    if (span.start..=span.end).contains(&destination) {
        return Ok(());
    }
    let count = span.len();
    if destination < span.start {
        devices
            .get_mut(destination..span.end)
            .ok_or(Invalid("device move range is invalid"))?
            .rotate_right(count);
    } else {
        devices
            .get_mut(span.start..destination)
            .ok_or(Invalid("device move range is invalid"))?
            .rotate_left(count);
    }
    Ok(())
}

/// Effect order and instrument order share local indices but distinct anchors.
pub(super) fn move_local_unit(
    track: &mut crate::Track,
    source: usize,
    destination: usize,
    before_instrument: bool,
) -> Result<(), Invalid> {
    let span = crate::device_inventory::serial_unit_span(&track.devices, source)?;
    if span.contains(&destination) && !before_instrument {
        return Ok(());
    }
    let count = span.len();
    let after_remove = if destination >= span.end {
        destination
            .checked_sub(count)
            .ok_or(Invalid("device position underflow"))?
    } else {
        destination
    };
    let gap = match track.instrument_position {
        Some(gap) => {
            let gap = if span.start < gap {
                gap.checked_sub(count)
                    .ok_or(Invalid("instrument position underflow"))?
            } else {
                gap
            };
            Some(if before_instrument || after_remove < gap {
                gap.checked_add(count)
                    .ok_or(Invalid("instrument position overflow"))?
            } else {
                gap
            })
        }
        None => None,
    };
    move_serial_unit(&mut track.devices, source, destination)?;
    track.instrument_position = gap;
    Ok(())
}

pub(super) fn move_device(
    project: &mut Project,
    id: DeviceId,
    target_track: TrackId,
    before: Option<DeviceId>,
) -> Result<(), Invalid> {
    let (source_index, source_position) = locate_device(project, id)?;
    let target_index = project
        .tracks
        .iter()
        .position(|track| track.id == target_track)
        .ok_or(Invalid("target track no longer exists"))?;
    if before == Some(id) && source_index == target_index {
        return Ok(());
    }
    if source_index == target_index {
        let destination = anchor_index(&project.tracks[source_index].devices, before)?;
        return move_local_unit(
            &mut project.tracks[source_index],
            source_position,
            destination,
            false,
        );
    }
    let destination = anchor_index(&project.tracks[target_index].devices, before)?;
    transfer_local_unit(
        project,
        source_index,
        source_position,
        target_index,
        destination,
        false,
    )
}

/// Transfer a complete root between distinct local owners on the private candidate.
/// Reserve bounded storage and compute both instrument gaps before draining nodes.
fn transfer_local_unit(
    project: &mut Project,
    source: usize,
    position: usize,
    target: usize,
    destination: usize,
    before_instrument: bool,
) -> Result<(), Invalid> {
    let source_track = &project.tracks[source];
    let span = crate::device_inventory::serial_unit_span(&source_track.devices, position)?;
    if source_track.devices[position].parent().is_some() {
        return Err(Invalid(
            "moving nested devices between tracks requires reparenting",
        ));
    }
    let count = span.len();
    let target_track = &project.tracks[target];
    if destination > target_track.devices.len() {
        return Err(Invalid("device insertion position is out of bounds"));
    }
    if target_track
        .devices
        .len()
        .checked_add(count)
        .is_none_or(|len| len > MAX_DEVICES_PER_TRACK)
    {
        return Err(Invalid("track device limit reached"));
    }
    let source_gap = source_track
        .instrument_position
        .map(|gap| {
            if position < gap {
                gap.checked_sub(count)
                    .ok_or(Invalid("instrument position underflow"))
            } else {
                Ok(gap)
            }
        })
        .transpose()?;
    let target_gap = target_track
        .instrument_position
        .map(|gap| {
            if before_instrument || destination < gap {
                gap.checked_add(count)
                    .ok_or(Invalid("instrument position overflow"))
            } else {
                Ok(gap)
            }
        })
        .transpose()?;
    let mut moving = Vec::new();
    moving
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve moving device unit"))?;
    project.tracks[target]
        .devices
        .try_reserve(count)
        .map_err(|_| Invalid("could not reserve destination device unit"))?;
    moving.extend(project.tracks[source].devices.drain(span));
    project.tracks[target]
        .devices
        .splice(destination..destination, moving);
    project.tracks[source].instrument_position = source_gap;
    project.tracks[target].instrument_position = target_gap;
    Ok(())
}

#[derive(Clone, Copy)]
enum DeviceLocation {
    Effect { track: usize, index: usize },
    Instrument { track: usize },
}

fn locate_chain_device(
    project: &Project,
    id: DeviceId,
    owner: Option<TrackId>,
) -> Result<DeviceLocation, Invalid> {
    for (track_index, track) in project.tracks.iter().enumerate() {
        if owner.is_some_and(|owner| owner != track.id()) {
            continue;
        }
        if let Some(index) = track.devices.iter().position(|device| device.id == id) {
            return Ok(DeviceLocation::Effect {
                track: track_index,
                index,
            });
        }
        if track
            .instrument
            .as_ref()
            .is_some_and(|device| device.id == id)
        {
            return Ok(DeviceLocation::Instrument { track: track_index });
        }
    }
    Err(Invalid("device no longer exists"))
}

fn chain_effect_index_before(
    track: &crate::Track,
    before: Option<DeviceId>,
) -> Result<usize, Invalid> {
    match before {
        Some(id) => {
            if track
                .instrument
                .as_ref()
                .is_some_and(|device| device.id == id)
            {
                return track
                    .instrument_position
                    .ok_or(Invalid("instrument position is missing"));
            }
            track
                .devices
                .iter()
                .position(|device| device.id == id)
                .ok_or(Invalid("device insertion anchor no longer exists"))
        }
        None => Ok(track.devices.len()),
    }
}

pub(super) fn move_track_device(
    project: &mut Project,
    id: DeviceId,
    source_track: Option<TrackId>,
    target_track: TrackId,
    before: Option<DeviceId>,
) -> Result<(), Invalid> {
    let source = locate_chain_device(project, id, source_track)?;
    let target_index = project
        .tracks
        .iter()
        .position(|track| track.id == target_track)
        .ok_or(Invalid("target track no longer exists"))?;
    let source_index = match source {
        DeviceLocation::Effect { track, .. } | DeviceLocation::Instrument { track } => track,
    };
    if before == Some(id) && source_index == target_index {
        return Ok(());
    }
    if let Some(anchor) = before {
        let anchor_location =
            locate_chain_device(project, anchor, source_track.map(|_| target_track))?;
        let anchor_track = match anchor_location {
            DeviceLocation::Effect { track, .. } | DeviceLocation::Instrument { track } => track,
        };
        if anchor_track != target_index {
            return Err(Invalid("device insertion anchor belongs to another track"));
        }
    }
    if let DeviceLocation::Effect { track, index } = source {
        if track == target_index {
            let target = &project.tracks[target_index];
            let destination = chain_effect_index_before(target, before)?;
            let before_instrument = before.is_some_and(|anchor| {
                target
                    .instrument
                    .as_ref()
                    .is_some_and(|instrument| instrument.id == anchor)
            });
            return move_local_unit(
                &mut project.tracks[target_index],
                index,
                destination,
                before_instrument,
            );
        }
        let target = &project.tracks[target_index];
        let destination = chain_effect_index_before(target, before)?;
        let before_instrument = before.is_some_and(|anchor| {
            target
                .instrument
                .as_ref()
                .is_some_and(|instrument| instrument.id == anchor)
        });
        return transfer_local_unit(
            project,
            track,
            index,
            target_index,
            destination,
            before_instrument,
        );
    }

    if matches!(source, DeviceLocation::Instrument { .. })
        && source_index != target_index
        && project.tracks[target_index].instrument.is_some()
    {
        return Err(Invalid("target track already has an instrument"));
    }
    let source_track = project.tracks[source_index].id;
    let receiver_transfer = project.tracks[source_index].source_id().filter(|source| {
        project
            .native_source(*source)
            .is_some_and(|definition| definition.receiver() == Some(source_track))
    });
    let binding = project.tracks[source_index]
        .instrument
        .take()
        .ok_or(Invalid("instrument slot is already empty"))?;
    project.tracks[source_index].instrument_position = None;
    project.tracks[source_index].retained_source_path = false;
    let target = &mut project.tracks[target_index];
    let position = chain_effect_index_before(target, before)?;
    target.instrument = Some(binding);
    target.instrument_position = Some(position);
    if let Some(source) = receiver_transfer {
        project.set_native_source_receiver(source, Some(target_track))?;
    }
    Ok(())
}

impl Project {
    /// Check a cross-track append against the same selection, capacity and slot
    /// rules used by the command. The preview does not copy any device state.
    pub fn validate_track_device_move(
        &self,
        source: TrackId,
        selected: &crate::DeviceSelectionIds,
        destination: TrackId,
    ) -> Result<(), Invalid> {
        self.track_device_move_order(source, selected, destination)
            .map(|_| ())
    }

    pub(super) fn track_device_move_order(
        &self,
        source: TrackId,
        selected: &crate::DeviceSelectionIds,
        destination: TrackId,
    ) -> Result<[Option<DeviceId>; MAX_DEVICES_PER_TRACK + 1], Invalid> {
        if source == destination {
            return Err(Invalid("drop onto another track to move devices"));
        }
        let source = self
            .track(source)
            .ok_or(Invalid("device source track no longer exists"))?;
        let target = self
            .track(destination)
            .ok_or(Invalid("device target track no longer exists"))?;
        let mut order = [None; MAX_DEVICES_PER_TRACK + 1];
        let mut order_len = 0;
        let mut selected_found = 0;
        let mut next_effect = 0;
        let mut subtree_end = 0;
        let mut effect_count = target.devices().len();
        for entry in source.ordered_device_chain() {
            match entry {
                crate::TrackDeviceRef::MidiProcessor(device)
                    if selected.ids().contains(&device.id()) =>
                {
                    return Err(Invalid(
                        "moving midi processors between tracks is unsupported",
                    ));
                }
                crate::TrackDeviceRef::MidiProcessor(_) => {}
                crate::TrackDeviceRef::Instrument(device)
                    if selected.ids().contains(&device.id()) =>
                {
                    if target.is_group() || target.instrument().is_some() {
                        return Err(Invalid("destination cannot accept another instrument"));
                    }
                    selected_found += 1;
                    order[order_len] = Some(device.id());
                    order_len += 1;
                }
                crate::TrackDeviceRef::Instrument(_) => {}
                crate::TrackDeviceRef::Effect(device) => {
                    let index = next_effect;
                    next_effect += 1;
                    if !selected.ids().contains(&device.id()) {
                        continue;
                    }
                    selected_found += 1;
                    // A selected root carries its complete subtree. A child
                    // selected alongside that root only contributes membership.
                    if index < subtree_end {
                        continue;
                    }
                    if device.parent().is_some() {
                        return Err(Invalid(
                            "moving nested devices between tracks requires reparenting",
                        ));
                    }
                    let span = crate::device_inventory::serial_unit_span(source.devices(), index)?;
                    subtree_end = span.end;
                    effect_count += span.len();
                    order[order_len] = Some(device.id());
                    order_len += 1;
                }
            }
        }
        if selected_found != selected.ids().len() {
            return Err(Invalid(
                "selected device no longer belongs to the source track",
            ));
        }
        if effect_count > MAX_DEVICES_PER_TRACK {
            return Err(Invalid("track device limit reached"));
        }
        Ok(order)
    }
}

pub(super) fn reorder_selection(
    project: &mut Project,
    owner: crate::DeviceChainOwner,
    selected: &crate::DeviceSelectionIds,
    before: Option<DeviceId>,
) -> Result<(), Invalid> {
    use crate::{DeviceChainOwner, TrackDeviceRef};

    let (effects, instrument) = match owner {
        DeviceChainOwner::Track(track) => {
            let track = project
                .track(track)
                .ok_or(Invalid("device track no longer exists"))?;
            let instrument = track
                .instrument()
                .map(|device| {
                    track
                        .instrument_position()
                        .map(|gap| (device, gap))
                        .ok_or(Invalid("instrument position is missing"))
                })
                .transpose()?;
            (track.devices(), instrument)
        }
        DeviceChainOwner::Main => (project.main_devices(), None),
        DeviceChainOwner::Return(id) => {
            let track = project
                .return_tracks()
                .iter()
                .find(|track| track.id() == id)
                .ok_or(Invalid("return no longer exists"))?;
            (track.devices(), None)
        }
    };
    let gap = instrument.map_or(effects.len(), |(_, gap)| gap);
    let (leading, trailing) = effects
        .split_at_checked(gap)
        .ok_or(Invalid("instrument position is out of bounds"))?;
    let order = leading
        .iter()
        .map(TrackDeviceRef::Effect)
        .chain(instrument.map(|(device, _)| TrackDeviceRef::Instrument(device)))
        .chain(trailing.iter().map(TrackDeviceRef::Effect));
    let mut roots = [None; MAX_DEVICES_PER_TRACK + 1];
    let mut selected_found = 0;
    let mut next_effect = 0;
    let mut subtree_end = 0;
    let mut found_drop = false;
    let mut anchor = None;
    for (node, root) in order.zip(&mut roots) {
        let (device, index) = match node {
            TrackDeviceRef::MidiProcessor(device) | TrackDeviceRef::Instrument(device) => {
                (device, None)
            }
            TrackDeviceRef::Effect(device) => {
                let index = next_effect;
                next_effect += 1;
                (device, Some(index))
            }
        };
        let id = device.id();
        let selected_here = selected.ids().contains(&id);
        selected_found += usize::from(selected_here);
        let covered = index.is_some_and(|index| index < subtree_end);
        if selected_here && !covered {
            if let Some(index) = index {
                subtree_end = crate::device_inventory::serial_unit_span(effects, index)?.end;
            }
            *root = Some(id);
        }
        // Interpret the drop gap in the remaining chain. A moving root and
        // every child it carries disappear from that gap together.
        found_drop |= before == Some(id);
        if found_drop && !selected_here && !covered && anchor.is_none() {
            anchor = Some(id);
        }
    }
    if selected_found != selected.ids().len() {
        return Err(Invalid("selected device no longer belongs to the chain"));
    }
    if before.is_some() && !found_drop {
        return Err(Invalid("device insertion anchor no longer exists"));
    }
    for device in roots.into_iter().flatten() {
        match owner {
            DeviceChainOwner::Track(track) => {
                move_track_device(project, device, Some(track), track, anchor)?
            }
            DeviceChainOwner::Main => {
                crate::main_devices::apply(
                    project,
                    crate::DeviceCommand::MoveMainDevice {
                        device,
                        before: anchor,
                    },
                )?;
            }
            DeviceChainOwner::Return(_) => {
                crate::returns::apply_device(
                    project,
                    crate::DeviceCommand::MoveReturnDevice {
                        device,
                        before: anchor,
                    },
                )?;
            }
        }
    }
    Ok(())
}
