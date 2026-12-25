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
fn anchor_index_in_section(
    devices: &[Device],
    split: usize,
    section: crate::DeviceChainSection,
    before: Option<DeviceId>,
) -> Result<usize, Invalid> {
    match before {
        Some(id) => {
            let idx = devices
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
            Ok(idx)
        }
        None => Ok(match section {
            crate::DeviceChainSection::Main => split,
            crate::DeviceChainSection::Out => devices.len(),
        }),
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
    target_section: crate::DeviceChainSection,
) -> Result<(), Invalid> {
    let split = track.out_section_start();
    let span = crate::device_inventory::serial_unit_span(&track.devices, source)?;
    let source_section = if span.start >= split {
        crate::DeviceChainSection::Out
    } else {
        crate::DeviceChainSection::Main
    };
    if span.contains(&destination) && !before_instrument && source_section == target_section {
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
    if source_section != target_section {
        match target_section {
            crate::DeviceChainSection::Out => {
                track.out_device_count = track
                    .out_device_count
                    .checked_add(count)
                    .ok_or(Invalid("out section device count overflow"))?;
            }
            crate::DeviceChainSection::Main => {
                track.out_device_count = track
                    .out_device_count
                    .checked_sub(count)
                    .ok_or(Invalid("out section device count underflow"))?;
            }
        }
    }
    Ok(())
}

pub(super) fn locate_midi_processor(project: &Project, id: DeviceId) -> Option<(usize, usize)> {
    project
        .tracks
        .iter()
        .enumerate()
        .find_map(|(track_index, track)| {
            track
                .midi_processors
                .iter()
                .position(|device| device.id == id)
                .map(|index| (track_index, index))
        })
}

fn move_midi_processor(
    project: &mut Project,
    source_index: usize,
    source_position: usize,
    target_index: usize,
    before: Option<DeviceId>,
) -> Result<(), Invalid> {
    if project.tracks[target_index].is_group() {
        return Err(Invalid("group tracks cannot host a midi processor"));
    }
    let target_track = &project.tracks[target_index];
    let destination = match before {
        Some(anchor) => {
            if let Some(pos) = target_track
                .midi_processors
                .iter()
                .position(|device| device.id == anchor)
            {
                pos
            } else if target_track.device_section(anchor) == Some(crate::DeviceChainSection::Main) {
                target_track.midi_processors.len()
            } else {
                return Err(Invalid("device insertion anchor no longer exists"));
            }
        }
        None => target_track.midi_processors.len(),
    };
    if source_index == target_index {
        if destination == source_position || destination == source_position + 1 {
            return Ok(());
        }
        let processors = &mut project.tracks[source_index].midi_processors;
        if destination < source_position {
            processors
                .get_mut(destination..=source_position)
                .ok_or(Invalid("device move range is invalid"))?
                .rotate_right(1);
        } else {
            processors
                .get_mut(source_position..destination)
                .ok_or(Invalid("device move range is invalid"))?
                .rotate_left(1);
        }
        return Ok(());
    }
    if project.tracks[target_index].midi_processors.len() >= crate::MAX_MIDI_PROCESSORS_PER_TRACK {
        return Err(Invalid("track midi processor limit reached"));
    }
    project.tracks[target_index]
        .midi_processors
        .try_reserve(1)
        .map_err(|_| Invalid("could not reserve destination midi processor slot"))?;
    let device = project.tracks[source_index]
        .midi_processors
        .remove(source_position);
    project.tracks[target_index]
        .midi_processors
        .insert(destination, device);
    Ok(())
}

pub(super) fn move_device(
    project: &mut Project,
    id: DeviceId,
    target_track: TrackId,
    before: Option<DeviceId>,
) -> Result<(), Invalid> {
    if let Some((source_index, source_position)) = locate_midi_processor(project, id) {
        let target_index = project
            .tracks
            .iter()
            .position(|track| track.id == target_track)
            .ok_or(Invalid("target track no longer exists"))?;
        if before == Some(id) && source_index == target_index {
            return Ok(());
        }
        return move_midi_processor(project, source_index, source_position, target_index, before);
    }
    let (source_index, source_position) = locate_device(project, id)?;
    let target_index = project
        .tracks
        .iter()
        .position(|track| track.id == target_track)
        .ok_or(Invalid("target track no longer exists"))?;
    let target_section = before
        .and_then(|anchor| project.tracks[target_index].device_section(anchor))
        .unwrap_or(crate::DeviceChainSection::Main);
    if before == Some(id) && source_index == target_index {
        return Ok(());
    }
    let split = project.tracks[target_index].out_section_start();
    if source_index == target_index {
        let destination = anchor_index_in_section(
            &project.tracks[source_index].devices,
            split,
            target_section,
            before,
        )?;
        return move_local_unit(
            &mut project.tracks[source_index],
            source_position,
            destination,
            false,
            target_section,
        );
    }
    let destination = anchor_index_in_section(
        &project.tracks[target_index].devices,
        split,
        target_section,
        before,
    )?;
    transfer_local_unit(
        project,
        source_index,
        source_position,
        target_index,
        destination,
        false,
        target_section,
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
    target_section: crate::DeviceChainSection,
) -> Result<(), Invalid> {
    let source_track = &project.tracks[source];
    let source_split = source_track.out_section_start();
    let span = crate::device_inventory::serial_unit_span(&source_track.devices, position)?;
    if source_track.devices[position].parent().is_some() {
        return Err(Invalid(
            "moving nested devices between tracks requires reparenting",
        ));
    }
    let count = span.len();
    let source_in_out = span.start >= source_split;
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
    if source_in_out {
        project.tracks[source].out_device_count = project.tracks[source]
            .out_device_count
            .checked_sub(count)
            .ok_or(Invalid("out section device count underflow"))?;
    }
    if target_section == crate::DeviceChainSection::Out {
        project.tracks[target].out_device_count = project.tracks[target]
            .out_device_count
            .checked_add(count)
            .ok_or(Invalid("out section device count overflow"))?;
    }
    project.tracks[source].instrument_position = source_gap;
    project.tracks[target].instrument_position = target_gap;
    Ok(())
}

#[derive(Clone, Copy)]
enum DeviceLocation {
    MidiProcessor { track: usize, index: usize },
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
        if let Some(index) = track
            .midi_processors
            .iter()
            .position(|device| device.id == id)
        {
            return Ok(DeviceLocation::MidiProcessor {
                track: track_index,
                index,
            });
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

fn chain_effect_index_before_in_section(
    track: &crate::Track,
    section: crate::DeviceChainSection,
    before: Option<DeviceId>,
) -> Result<usize, Invalid> {
    let split = track.out_section_start();
    match before {
        Some(id) => {
            if track
                .instrument
                .as_ref()
                .is_some_and(|device| device.id == id)
            {
                if section == crate::DeviceChainSection::Out {
                    return Err(Invalid(
                        "device insertion anchor belongs to another section",
                    ));
                }
                return track
                    .instrument_position
                    .ok_or(Invalid("instrument position is missing"));
            }
            let idx = track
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
            Ok(idx)
        }
        None => Ok(match section {
            crate::DeviceChainSection::Main => split,
            crate::DeviceChainSection::Out => track.devices.len(),
        }),
    }
}

pub(super) fn move_track_device(
    project: &mut Project,
    id: DeviceId,
    source_track: Option<TrackId>,
    target_track: TrackId,
    before: Option<DeviceId>,
) -> Result<(), Invalid> {
    let section = before
        .and_then(|anchor| {
            project
                .track(target_track)
                .and_then(|track| track.device_section(anchor))
        })
        .unwrap_or(crate::DeviceChainSection::Main);
    move_track_device_in_section(project, id, source_track, target_track, section, before)
}

pub(super) fn move_track_device_in_section(
    project: &mut Project,
    id: DeviceId,
    source_track: Option<TrackId>,
    target_track: TrackId,
    target_section: crate::DeviceChainSection,
    before: Option<DeviceId>,
) -> Result<(), Invalid> {
    let source = locate_chain_device(project, id, source_track)?;
    let target_index = project
        .tracks
        .iter()
        .position(|track| track.id == target_track)
        .ok_or(Invalid("target track no longer exists"))?;
    let source_index = match source {
        DeviceLocation::MidiProcessor { track, .. }
        | DeviceLocation::Effect { track, .. }
        | DeviceLocation::Instrument { track } => track,
    };
    if before == Some(id) && source_index == target_index {
        let same_section = project.tracks[source_index].device_section(id) == Some(target_section);
        if same_section {
            return Ok(());
        }
    }
    if let Some(anchor) = before {
        let anchor_location =
            locate_chain_device(project, anchor, source_track.map(|_| target_track))?;
        let anchor_track = match anchor_location {
            DeviceLocation::MidiProcessor { track, .. }
            | DeviceLocation::Effect { track, .. }
            | DeviceLocation::Instrument { track } => track,
        };
        if anchor_track != target_index {
            return Err(Invalid("device insertion anchor belongs to another track"));
        }
    }
    if let DeviceLocation::MidiProcessor { track, index } = source {
        if target_section == crate::DeviceChainSection::Out {
            return Err(Invalid(
                "midi processors cannot be placed in the out section",
            ));
        }
        return move_midi_processor(project, track, index, target_index, before);
    }
    if let DeviceLocation::Effect { track, index } = source {
        if track == target_index {
            let target = &project.tracks[target_index];
            let destination = chain_effect_index_before_in_section(target, target_section, before)?;
            let before_instrument = target_section == crate::DeviceChainSection::Main
                && before.is_some_and(|anchor| {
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
                target_section,
            );
        }
        let target = &project.tracks[target_index];
        let destination = chain_effect_index_before_in_section(target, target_section, before)?;
        let before_instrument = target_section == crate::DeviceChainSection::Main
            && before.is_some_and(|anchor| {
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
            target_section,
        );
    }

    if target_section == crate::DeviceChainSection::Out {
        return Err(Invalid("instruments cannot be placed in the out section"));
    }
    let source_track = project.tracks[source_index].id;
    if source_index != target_index {
        if project.group_instrument_owner(source_track).is_some() {
            return Err(Invalid("move the instrument from its group instead"));
        }
        project.release_group_instrument(source_track);
        project.release_borrowed_instrument(target_track)?;
    }
    if matches!(source, DeviceLocation::Instrument { .. })
        && source_index != target_index
        && project.tracks[target_index].instrument.is_some()
    {
        return Err(Invalid("target track already has an instrument"));
    }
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
    if source_index != target_index {
        project.tracks[source_index].retained_source_path = false;
    }
    let target = &mut project.tracks[target_index];
    let position =
        chain_effect_index_before_in_section(target, crate::DeviceChainSection::Main, before)?;
    target.instrument = Some(binding);
    target.instrument_position = Some(position);
    if source_index != target_index
        && let Some(source) = receiver_transfer
    {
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
    ) -> Result<
        [Option<DeviceId>; MAX_DEVICES_PER_TRACK + crate::MAX_MIDI_PROCESSORS_PER_TRACK + 1],
        Invalid,
    > {
        if source == destination {
            return Err(Invalid("drop onto another track to move devices"));
        }
        let source = self
            .track(source)
            .ok_or(Invalid("device source track no longer exists"))?;
        let target = self
            .track(destination)
            .ok_or(Invalid("device target track no longer exists"))?;
        let mut order = [None; MAX_DEVICES_PER_TRACK + crate::MAX_MIDI_PROCESSORS_PER_TRACK + 1];
        let mut order_len = 0;
        let mut selected_found = 0;
        let mut next_effect = 0;
        let mut subtree_end = 0;
        let mut effect_count = target.devices().len();
        let mut midi_processor_count = target.midi_processors().len();
        for entry in source.ordered_device_chain() {
            match entry {
                crate::TrackDeviceRef::MidiProcessor(device)
                    if selected.ids().contains(&device.id()) =>
                {
                    if target.is_group() {
                        return Err(Invalid("group tracks cannot host a midi processor"));
                    }
                    midi_processor_count += 1;
                    if midi_processor_count > crate::MAX_MIDI_PROCESSORS_PER_TRACK {
                        return Err(Invalid("track midi processor limit reached"));
                    }
                    selected_found += 1;
                    order[order_len] = Some(device.id());
                    order_len += 1;
                }
                crate::TrackDeviceRef::MidiProcessor(_) => {}
                crate::TrackDeviceRef::Instrument(device)
                    if selected.ids().contains(&device.id()) =>
                {
                    if self.has_own_instrument(target) {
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

pub(super) fn reorder_selection_in_section(
    project: &mut Project,
    owner: crate::DeviceChainOwner,
    section: crate::DeviceChainSection,
    selected: &crate::DeviceSelectionIds,
    before: Option<DeviceId>,
) -> Result<(), Invalid> {
    use crate::{DeviceChainOwner, DeviceChainSection, TrackDeviceRef};

    let (midi_processors, effects, split, instrument) = match owner {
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
            (
                track.midi_processors(),
                track.devices(),
                track.out_section_start(),
                instrument,
            )
        }
        DeviceChainOwner::Main => (
            &[][..],
            project.main_devices(),
            project.main_out_section_start(),
            None,
        ),
        DeviceChainOwner::Return(id) => {
            let track = project
                .return_tracks()
                .iter()
                .find(|track| track.id() == id)
                .ok_or(Invalid("return no longer exists"))?;
            (&[][..], track.devices(), track.out_section_start(), None)
        }
    };
    if section == DeviceChainSection::Out
        && midi_processors
            .iter()
            .any(|device| selected.ids().contains(&device.id()))
    {
        return Err(Invalid(
            "midi processors cannot be placed in the out section",
        ));
    }
    if section == DeviceChainSection::Out
        && instrument.is_some_and(|(device, _)| selected.ids().contains(&device.id()))
    {
        return Err(Invalid("instruments cannot be placed in the out section"));
    }
    let gap = instrument.map_or(effects.len(), |(_, gap)| gap);
    let (leading, trailing) = effects
        .split_at_checked(gap)
        .ok_or(Invalid("instrument position is out of bounds"))?;
    let order = midi_processors
        .iter()
        .map(TrackDeviceRef::MidiProcessor)
        .chain(leading.iter().map(TrackDeviceRef::Effect))
        .chain(instrument.map(|(device, _)| TrackDeviceRef::Instrument(device)))
        .chain(trailing.iter().map(TrackDeviceRef::Effect));
    let mut roots = [None; MAX_DEVICES_PER_TRACK + crate::MAX_MIDI_PROCESSORS_PER_TRACK + 1];
    let mut selected_found = 0;
    let mut next_effect = 0;
    let mut subtree_end = 0;
    let mut found_drop = false;
    let mut anchor = None;
    for (node, root) in order.zip(&mut roots) {
        let (device, index, node_section) = match node {
            TrackDeviceRef::MidiProcessor(device) | TrackDeviceRef::Instrument(device) => {
                (device, None, DeviceChainSection::Main)
            }
            TrackDeviceRef::Effect(device) => {
                let index = next_effect;
                next_effect += 1;
                let node_section = if index >= split {
                    DeviceChainSection::Out
                } else {
                    DeviceChainSection::Main
                };
                (device, Some(index), node_section)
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
        if before == Some(id) {
            if node_section != section {
                return Err(Invalid(
                    "device insertion anchor belongs to another section",
                ));
            }
            found_drop = true;
        }
        // Interpret the drop gap within the target section only so a moving root
        // at the end of Main never latches onto the first device of Out.
        if found_drop && node_section == section && !selected_here && !covered && anchor.is_none() {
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
                move_track_device_in_section(project, device, Some(track), track, section, anchor)?
            }
            DeviceChainOwner::Main => {
                crate::main_devices::move_in_section(project, device, section, anchor)?;
            }
            DeviceChainOwner::Return(_) => {
                crate::returns::move_return_device_in_section(project, device, section, anchor)?;
            }
        }
    }
    Ok(())
}
