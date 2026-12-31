//! Project-local authored track metadata. No PCM, runtime device instances or UI
//! selection is copied. Control owns capture and destruction; paste runs inside
//! the editor's prepare-before-commit transaction and ordinary history boundary.
//! All track/device/clip/note/route births receive fresh global IDs. Immutable
//! audio processing roots remain shared; MIDI sources receive independent notes.
mod library;
mod transfer;

use crate::{
    Asset, AssetId, AudioFeed, ClipId, Created, DeviceId, Invalid, MidiRoute, Project,
    RoutingOwner, SessionCell, SessionCellContent, TempoMap, Track, TrackId, TrackSelectionIds,
};
use std::{collections::BTreeMap, sync::Arc};

/// Frozen full-track or setup-only content, valid only in the originating open
/// project. The service clears its clipboard on project replacement. Asset
/// metadata, scene and route dependencies are checked again at paste admission.
/// Setup-only copies retain mixer/gain automation and the complete device chain,
/// including both A/B authored states. Arrangement clips and output mute
/// ranges, and Session cells, are omitted.
#[derive(Clone, Debug)]
pub struct TrackClipboard {
    transfer: Option<transfer::Transfer>,
    tempo: Arc<TempoMap>,
    tracks: Vec<Track>,
    cells: Vec<SessionCell>,
    assets: Vec<(AssetId, Asset)>,
    audio: Vec<AudioFeed>,
    midi: Vec<MidiRoute>,
    outputs: Vec<crate::DeviceOutputRoute>,
    external_outputs: Vec<crate::DeviceOutputRoute>,
    sidechains: BTreeMap<DeviceId, TrackId>,
    external_sidechains: Vec<crate::SidechainRoute>,
}

fn track_device_assets(track: &Track) -> impl Iterator<Item = AssetId> + '_ {
    track
        .owned_devices()
        .chain(
            track
                .instrument
                .iter()
                .flat_map(|binding| binding.devices()),
        )
        .flat_map(|device| device.authored_states())
        .flat_map(|state| state.asset_references())
        .map(|reference| AssetId(reference.asset.value()))
}

/// A setup-only capture for one source row. It never contains other clips or
/// incoming feeds and never replaces the user's track clipboard.
#[derive(Debug, Clone)]
pub struct ClipTrackSetup(TrackClipboard);

impl ClipTrackSetup {
    pub fn capture(
        project: &Project,
        source: TrackId,
        before: Option<TrackId>,
    ) -> Result<Self, Invalid> {
        let row = project
            .track(source)
            .filter(|t| !t.is_group() && !t.is_frozen())
            .ok_or(Invalid("choose an unfrozen source track"))?;
        let destination = project.track_destination_before(before)?;
        // Keep playing the shared instrument even through nested groups. Only
        // make an independent copy when the destination would lose that sound.
        let carry_instrument =
            row.source_id() != project.enclosing_group_source(destination.parent_group)?;
        let mut setup = project.capture_tracks_inner(
            &TrackSelectionIds::new(&[source])?,
            true,
            carry_instrument.then_some(source),
        )?;
        setup.audio.clear();
        setup.midi.clear();
        Ok(Self(setup))
    }

    pub(crate) fn move_clip(
        &self,
        project: &mut Project,
        source: TrackId,
        clip: ClipId,
        before: Option<TrackId>,
        position: crate::ClipGroupPosition,
    ) -> Result<Created, Invalid> {
        use crate::{ClipCommand, ClipGroupPosition, Command, MidiCommand};
        let row = project
            .track(source)
            .ok_or(Invalid("clip source track no longer exists"))?;
        let on_source = match position {
            ClipGroupPosition::Audio(_) => row.clips().iter().any(|c| c.id() == clip),
            ClipGroupPosition::Midi(_) => row.midi_clips().iter().any(|c| c.id() == clip),
        };
        if !on_source {
            return Err(Invalid("clip source changed"));
        }
        let track = self.insert_clip_track(project, source, before)?;
        let command = match position {
            ClipGroupPosition::Audio(start) => {
                Command::from(ClipCommand::MoveClip { clip, track, start })
            }
            ClipGroupPosition::Midi(start) => {
                Command::from(MidiCommand::MoveMidiClip { clip, track, start })
            }
        };
        project.apply(command)?;
        Ok(Created::Track(track))
    }

    pub(crate) fn insert_clip_track(
        &self,
        project: &mut Project,
        source: TrackId,
        before: Option<TrackId>,
    ) -> Result<TrackId, Invalid> {
        use crate::TrackOutputDestination;
        let row = project
            .track(source)
            .filter(|row| !row.is_frozen() && self.0.tracks.first().map(Track::id) == Some(source))
            .ok_or(Invalid("clip source changed"))?;
        let destination = project.track_destination_before(before)?;
        let output = match row.output_destination() {
            TrackOutputDestination::Default if row.parent_group() != destination.parent_group => {
                row.parent_group()
                    .map_or(TrackOutputDestination::Main, TrackOutputDestination::Track)
            }
            other => other,
        };
        let Created::Tracks { first: track, .. } = paste(project, &self.0, destination)? else {
            return Err(Invalid("missing new clip track"));
        };
        project.set_track_output(track, output)?;
        Ok(track)
    }
}

impl TrackClipboard {
    /// True when any captured track carries an instrument or MIDI clip, or any
    /// captured Session cell carries a MIDI clip.
    pub fn contains_instruments_or_midi(&self) -> bool {
        self.tracks
            .iter()
            .any(|track| track.instrument().is_some() || !track.midi_clips().is_empty())
            || self
                .cells
                .iter()
                .any(|cell| matches!(cell.content(), SessionCellContent::Midi(_)))
    }
}

impl Project {
    pub fn capture_tracks(
        &self,
        selection: &TrackSelectionIds,
        without_clips: bool,
    ) -> Result<TrackClipboard, Invalid> {
        self.capture_tracks_inner(selection, without_clips, None)
    }

    fn capture_tracks_inner(
        &self,
        selection: &TrackSelectionIds,
        without_clips: bool,
        include_borrowed_instrument_on: Option<TrackId>,
    ) -> Result<TrackClipboard, Invalid> {
        let expanded = self.expand_with_drum_pads(selection)?;
        let ids = expanded.ids();
        let mut tracks = Vec::new();
        tracks
            .try_reserve_exact(ids.len())
            .map_err(|_| Invalid("could not reserve track clipboard"))?;
        for track in self
            .tracks()
            .iter()
            .filter(|track| ids.contains(&track.id()))
        {
            let mut copy = track.clone();
            if Some(track.id()) != include_borrowed_instrument_on
                && self.group_instrument_owner(track.id()).is_some()
            {
                // A copy plays the instrument of the group it lands in.
                copy.instrument = None;
                copy.instrument_position = None;
            }
            if without_clips {
                copy.content = Default::default();
                copy.frozen = None;
                copy.group_output_mutes = Default::default();
                copy.focal_ranges = Default::default();
            }
            tracks.push(copy);
        }
        let cells = if without_clips {
            Vec::new()
        } else if tracks.len() == self.tracks().len() {
            self.session_cells().to_vec()
        } else {
            self.session_cells()
                .iter()
                .filter(|cell| ids.contains(&cell.track()))
                .cloned()
                .collect()
        };
        let mut asset_ids = std::collections::BTreeSet::new();
        let mut sidechains = BTreeMap::new();
        for track in &tracks {
            if !self.sidechains().is_empty() {
                for effect in track.devices() {
                    if let Ok(index) = self
                        .sidechains()
                        .binary_search_by_key(&effect.id(), |route| route.device)
                    {
                        sidechains.insert(effect.id(), self.sidechains()[index].source);
                    }
                }
            }
            if let Some(freeze) = track.frozen() {
                asset_ids.insert(freeze.asset);
            }
            asset_ids.extend(
                track
                    .clips()
                    .iter()
                    .flat_map(|clip| clip.referenced_assets()),
            );
            asset_ids.extend(track_device_assets(track));
        }
        for cell in &cells {
            if let SessionCellContent::Audio(clip) = cell.content() {
                asset_ids.extend(clip.referenced_assets());
            }
        }
        let assets = asset_ids
            .into_iter()
            .map(|id| {
                self.asset(id)
                    .cloned()
                    .map(|asset| (id, asset))
                    .ok_or(Invalid("copied track references missing media"))
            })
            .collect::<Result<_, _>>()?;
        let mut outputs = Vec::new();
        let mut external_outputs = Vec::new();
        if !self.device_output_routes().is_empty() {
            let devices: std::collections::BTreeSet<_> = tracks
                .iter()
                .flat_map(|track| track.devices().iter().chain(track.instrument()))
                .map(|device| device.id())
                .collect();
            for route in self.device_output_routes() {
                if devices.contains(&route.device) {
                    outputs.push(*route);
                } else if let crate::DeviceOutputDestination::Track(id) = route.destination
                    && ids.contains(&id)
                {
                    external_outputs.push(*route);
                }
            }
        }
        Ok(TrackClipboard {
            transfer: None,
            external_outputs,
            outputs,
            tempo: Arc::clone(&self.tempo_map),
            tracks,
            cells,
            external_sidechains: self
                .sidechains()
                .iter()
                .filter(|route| {
                    ids.contains(&route.source) && !sidechains.contains_key(&route.device)
                })
                .copied()
                .collect(),
            sidechains,
            assets,
            audio: self
                .audio_feeds()
                .iter()
                .copied()
                .filter(|r| {
                    ids.contains(&r.destination())
                        || matches!(r.source(), RoutingOwner::Track(id) if ids.contains(&id))
                })
                .collect(),
            midi: self
                .midi_routes()
                .iter()
                .copied()
                .filter(|r| ids.contains(&r.destination()) || ids.contains(&r.source()))
                .collect(),
        })
    }
}

/// Track paste makes every copied MIDI placement independent, including
/// placements that shared a single source when the clipboard was captured.
fn check_capacity(project: &Project, clipboard: &TrackClipboard) -> Result<(), Invalid> {
    if project
        .session
        .cells
        .len()
        .saturating_add(clipboard.cells.len())
        > crate::MAX_SESSION_CELLS
    {
        return Err(Invalid("session cell limit reached"));
    }
    let mut clips = 0_usize;
    let mut notes = 0_usize;
    for track in &clipboard.tracks {
        clips += track.clips().len() + track.midi_clips().len();
        for clip in track.midi_clips() {
            notes = notes.saturating_add(clip.notes().len());
        }
    }
    for cell in &clipboard.cells {
        match &cell.content {
            SessionCellContent::Audio(_) => clips += 1,
            SessionCellContent::Midi(clip) => {
                clips += 1;
                notes = notes.saturating_add(clip.source.notes.len());
            }
            SessionCellContent::Stop => {}
        }
    }
    if clips != 0 && crate::midi::clip_count(project).saturating_add(clips) > crate::MAX_CLIPS {
        return Err(Invalid("clip limit reached"));
    }
    if notes != 0
        && crate::midi::note_count(project).saturating_add(notes) > crate::midi_note_capacity()
    {
        return Err(Invalid("midi note limit reached"));
    }
    Ok(())
}

/// Retarget the key before validating the copy, so there is never a
/// collision with the original. Normal paste owns the full device remap.
pub(crate) fn copy_drum_pad(
    project: &mut Project,
    track: TrackId,
    key: u8,
) -> Result<TrackId, Invalid> {
    let selection = TrackSelectionIds::new(&[track])?;
    let destination = project.track_destination_after_selection(&selection)?;
    let mut clipboard = project.capture_tracks(&selection, false)?;
    let [pad] = clipboard.tracks.as_mut_slice() else {
        return Err(Invalid("select one drum pad channel"));
    };
    let crate::TrackKind::DrumPad { receive_note, .. } = &mut pad.kind else {
        return Err(Invalid("select a drum pad channel"));
    };
    *receive_note = key;
    let Created::Tracks { first, .. } = paste(project, &clipboard, destination)? else {
        return Err(Invalid("could not copy drum pad channel"));
    };
    Ok(first)
}

pub(crate) fn paste(
    project: &mut Project,
    clipboard: &TrackClipboard,
    destination: crate::TrackDestination,
) -> Result<Created, Invalid> {
    if clipboard.tempo.sample_rate() != project.sample_rate() {
        return Err(Invalid("track clipboard belongs to another sample rate"));
    }
    let index = project.track_hierarchy()?.insertion(destination)?;
    let placement = clipboard
        .transfer
        .as_ref()
        .and_then(|transfer| transfer.placement)
        .unwrap_or_default();
    let existing = placement.existing;
    if existing.is_none()
        && project
            .tracks
            .len()
            .checked_add(clipboard.tracks.len())
            .is_none_or(|n| n > crate::MAX_TRACKS)
    {
        return Err(Invalid("track limit reached"));
    }
    clipboard.install_import(project)?;
    for (id, asset) in &clipboard.assets {
        if project.asset(*id) != Some(asset) {
            return Err(Invalid("copied media no longer matches the project"));
        }
    }
    if !clipboard.cells.is_empty() {
        let scenes: std::collections::BTreeSet<_> =
            project.scenes().iter().map(|scene| scene.id()).collect();
        // Scene-major runs need one lookup; arbitrary insertion order is valid too.
        for cells in clipboard.cells.chunk_by(|a, b| a.scene() == b.scene()) {
            if !scenes.contains(&cells[0].scene()) {
                return Err(Invalid("copied session scene no longer exists"));
            }
        }
    }
    check_capacity(project, clipboard)?;
    let (first, last) = if let Some(id) = existing {
        (id.value(), id.value())
    } else {
        project.allocate_id_range(clipboard.tracks.len())?
    };
    let mut remap = BTreeMap::new();
    for (offset, track) in clipboard.tracks.iter().enumerate() {
        let offset = u64::try_from(offset).map_err(|_| Invalid("track id offset overflow"))?;
        remap.insert(
            track.id(),
            TrackId(
                first
                    .checked_add(offset)
                    .ok_or(Invalid("track id overflow"))?,
            ),
        );
    }
    let mapped = |id: TrackId| remap.get(&id).copied().unwrap_or(id);
    let mut copies = clipboard.tracks.clone();
    let mut used_names = project.track_name_keys(None);
    let mut sidechains = Vec::new();
    let mut outputs = Vec::new();
    let mut device_copies = BTreeMap::new();
    let retime = project.tempo_map != clipboard.tempo;
    for (track, original) in copies.iter_mut().zip(&clipboard.tracks) {
        track.id = mapped(track.id);
        track.name = crate::track_name::unique_track_name(&track.name, &mut used_names);
        track.parent_group = track
            .parent_group
            .and_then(|parent| remap.get(&parent).copied())
            .or(destination.parent_group);
        track.output_destination = match track.output_destination {
            // A pad's rack owns its audio return. A whole-kit copy gets
            // the new rack, a single local pad copy keeps its existing one.
            crate::TrackOutputDestination::Track(target)
                if track.is_drum_pad() && clipboard.transfer.is_none() =>
            {
                crate::TrackOutputDestination::Track(mapped(target))
            }
            crate::TrackOutputDestination::Track(target) => remap
                .get(&target)
                .copied()
                .map(crate::TrackOutputDestination::Track)
                .unwrap_or(crate::TrackOutputDestination::Default),
            crate::TrackOutputDestination::Return(bus) => {
                if project.return_tracks().iter().any(|r| r.id() == bus) {
                    crate::TrackOutputDestination::Return(bus)
                } else {
                    crate::TrackOutputDestination::Default
                }
            }
            other => other,
        };
        if !track.focal_ranges.is_empty() {
            let filtered: Vec<_> = track
                .focal_ranges
                .iter()
                .copied()
                .filter(|range| project.mark_type(range.mark_type()).is_some())
                .collect();
            if filtered.len() != track.focal_ranges.len() {
                track.focal_ranges = filtered.into();
            }
        }
        track.sends.retain(|send| {
            project
                .return_tracks()
                .iter()
                .any(|r| r.id() == send.return_track())
        });
        track
            .send_lanes
            .retain(|(id, _)| project.return_tracks().iter().any(|r| r.id() == *id));
        track.retained_source_path = false;
        let mut device_ids = Vec::new();
        device_ids
            .try_reserve_exact(track.devices.len())
            .map_err(|_| Invalid("could not reserve copied device identities"))?;
        for device in &mut track.devices {
            // Canonical preorder puts each parent before its descendants. Keep
            // those relationships inside this independent copy, never its source.
            let parent = device
                .parent
                .map(|parent| {
                    device_ids
                        .iter()
                        .find_map(|(old, new)| (*old == parent).then_some(*new))
                        .ok_or(Invalid("copied device parent is missing"))
                })
                .transpose()?;
            let id = DeviceId(project.allocate_id()?);
            if clipboard.transfer.is_none() {
                device
                    .modulation
                    .remap_input_tracks(|track| Some(mapped(track)));
            }
            if let Some(&key) = clipboard.sidechains.get(&device.id) {
                sidechains.push((id, mapped(key)));
            }
            device_ids.push((device.id, id));
            device.id = id;
            device.parent = parent;
        }
        for processor in &mut track.midi_processors {
            let id = DeviceId(project.allocate_id()?);
            device_copies.insert(processor.id, id);
            processor.id = id;
        }
        device_copies.extend(device_ids.iter().copied());
        if let Some(binding) = &track.instrument {
            // Duplicating a track is an explicit independent-copy operation;
            // it receives a new source and device identity, unlike linking.
            let copied = project.copy_source_binding(binding, track.id)?;
            device_copies.extend(
                binding
                    .devices()
                    .map(crate::Device::id)
                    .zip(copied.devices().map(crate::Device::id)),
            );
            if !clipboard.outputs.is_empty() {
                device_ids.push((binding.id(), copied.id()));
            }
            track.instrument = Some(copied);
            track.retained_source_path = track.is_group();
        }
        if !clipboard.outputs.is_empty() {
            for (original, copy) in device_ids {
                let first = clipboard
                    .outputs
                    .partition_point(|route| route.device < original);
                for route in clipboard.outputs[first..]
                    .iter()
                    .take_while(|r| r.device == original)
                {
                    let destination = match route.destination {
                        crate::DeviceOutputDestination::Track(id) => {
                            crate::DeviceOutputDestination::Track(mapped(id))
                        }
                        other => other,
                    };
                    outputs.push((copy, route.bus_index, destination));
                }
            }
        }

        for clip in &mut track.content.audio_clips {
            clip.id = ClipId(project.allocate_id()?);
        }
        for clip in &mut track.content.midi_clips {
            (clip.id, clip.source) = project.copy_midi_source(&clip.source)?;
        }
        if retime {
            crate::project_tempo::retime_track(
                track,
                original.clips(),
                &clipboard.tempo,
                project.tempo_map(),
            )?;
        }
        if let Some(start) = placement.start {
            if let Some(audio) = track.content.audio_clips.first_mut() {
                *audio = audio.moved_to(
                    project.tempo_map().beat_to_frame(start)?,
                    project.tempo_map(),
                )?;
            }
            if let Some(midi) = track.content.midi_clips.first_mut() {
                crate::midi::validate_clip(start, midi.length())?;
                midi.start = start;
            }
        }
    }
    let mut transferred_banks = Vec::new();
    for track in &mut copies {
        if clipboard.transfer.is_some() {
            for device in track.owned_devices().chain(
                track
                    .instrument
                    .iter()
                    .flat_map(|binding| binding.devices()),
            ) {
                if !device.modulation().is_empty() {
                    let bank = project.import_track_modulation(
                        device.modulation(),
                        &device_copies,
                        &remap,
                    )?;
                    transferred_banks.push((device.id(), bank));
                }
            }
        }
        track.remap_group_device_automation(&device_copies, |device| {
            clipboard.transfer.is_none() && project.device(device).is_some()
        });
    }
    if let Some(id) = existing {
        placement.merge(
            project,
            id,
            copies.pop().ok_or(Invalid("missing imported track"))?,
        )?;
    }
    project
        .tracks
        .try_reserve(copies.len())
        .map_err(|_| Invalid("could not reserve pasted tracks"))?;
    for (offset, track) in copies.into_iter().enumerate() {
        project.tracks.insert(index + offset, track);
    }
    // Update canonical sources and their newly installed bindings together.
    for (device, bank) in transferred_banks {
        project.edit_device(device, |entry| {
            entry.modulation = bank;
            Ok(())
        })?;
    }
    if !clipboard.cells.is_empty() {
        project
            .session
            .cells
            .try_reserve(clipboard.cells.len())
            .map_err(|_| Invalid("could not reserve pasted session cells"))?;
    }
    let first_cell = project.session.cells.len();
    let mut clip_copies = BTreeMap::new();
    for original in &clipboard.cells {
        let mut cell = original.clone();
        cell.track = mapped(cell.track);
        match &mut cell.content {
            SessionCellContent::Audio(clip) => clip.body_mut().id = ClipId(project.allocate_id()?),
            SessionCellContent::Midi(clip) => {
                (clip.id, clip.source) = project.copy_midi_source(&clip.source)?;
            }
            SessionCellContent::Stop => {}
        }
        if let (Some(from), Some(to)) = (original.content.clip_id(), cell.content.clip_id()) {
            clip_copies.insert(from, to);
        }
        project.session.cells.push(cell);
    }
    for cell in &mut project.session.cells[first_cell..] {
        crate::session::clip_follow::remap(&mut cell.content, &clip_copies);
    }
    for (device, bus, dest) in outputs {
        project.set_device_output_route(device, bus, Some(dest))?;
    }
    // A cut deletes a bus routed into the removed destination. Restore it
    // only if the surviving device hasn't been rerouted since capture.
    for route in &clipboard.external_outputs {
        let crate::DeviceOutputDestination::Track(old) = route.destination else {
            continue;
        };
        if project.track(old).is_none()
            && project.device_output_source_owner(route.device).is_ok()
            && project
                .device_output_routes()
                .binary_search_by_key(&(route.device, route.bus_index), |r| {
                    (r.device, r.bus_index)
                })
                .is_err()
        {
            project.set_device_output_route(
                route.device,
                route.bus_index,
                Some(crate::DeviceOutputDestination::Track(mapped(old))),
            )?;
        }
    }
    for (device, key) in sidechains {
        project.set_sidechain(device, Some(key))?;
    }
    // A cut removes the original key track. Restore only routes that lost
    // their input; repeated pastes leave the first restored connection intact.
    for route in &clipboard.external_sidechains {
        if project.track(route.source).is_none()
            && project.sidechain_destination(route.device).is_ok()
            && project
                .sidechains()
                .binary_search_by_key(&route.device, |r| r.device)
                .is_err()
        {
            project.set_sidechain(route.device, Some(mapped(route.source)))?;
        }
    }
    for route in &clipboard.audio {
        let source = match route.source() {
            RoutingOwner::Track(id) => RoutingOwner::Track(mapped(id)),
            other => other,
        };
        project.set_audio_feed(source, mapped(route.destination()), route.gain())?;
    }
    for route in &clipboard.midi {
        // Incoming MIDI is destination-owned. Never replace an outside track's
        // selected bus during duplication. A cut can restore a now-orphaned link
        // only while its original source is absent and destination unassigned.
        let owns_destination = remap.contains_key(&route.destination());
        let restore_cut = project.track(route.source()).is_none()
            && project.track(route.destination()).is_some()
            && !project
                .midi_routes()
                .iter()
                .any(|r| r.destination() == route.destination());
        if owns_destination || restore_cut {
            project.set_midi_source(mapped(route.destination()), Some(mapped(route.source())))?;
        }
    }
    // Includes sends, IDs, device assets, occupancy, counts, session and route
    // invariants. A refusal is discarded by the enclosing editor transaction.
    project.validate_in_place()?;
    if existing.is_some() {
        return Ok(Created::None);
    }
    Ok(Created::Tracks {
        first: TrackId(first),
        last: TrackId(last),
    })
}

#[cfg(test)]
#[path = "track_clipboard_tests.rs"]
mod tests;
