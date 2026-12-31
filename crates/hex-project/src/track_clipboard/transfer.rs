//! Prepare a destination-bound track paste. Only routes wholly inside the
//! selection cross the project boundary. Session cells align by scene ordinal.
//! IDs reserved here are consumed inside the same history edit as the tracks.
use super::*;
use crate::{Device, DeviceComparison, Scene, SceneId, TrackOutputDestination};
use hex_lattice_contract::{DeviceAssetKey, NativeDeviceState};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Clone, Debug)]
pub(super) struct Transfer {
    pub(super) placement: Option<library::Placement>,
    next_id: u64,
    retained_clip_ids: usize,
    scenes: Vec<Scene>,
}

impl Project {
    /// An archived track uses a new project ID space. Remap its banks only
    /// after every device is known, including targets later in the chain.
    pub(super) fn import_track_modulation(
        &mut self,
        bank: &crate::DeviceModulation,
        devices: &BTreeMap<DeviceId, DeviceId>,
        tracks: &BTreeMap<TrackId, TrackId>,
    ) -> Result<crate::DeviceModulation, Invalid> {
        use crate::{
            MixerModulationTarget as Mixer, ModulationDestination as Destination,
            ModulationRouteId, ModulationSourceId,
        };
        let mut sources = bank.sources().to_vec();
        let mut ids = BTreeMap::new();
        for source in &mut sources {
            let id = ModulationSourceId::new(self.allocate_id()?)
                .map_err(|_| Invalid("copied modulation source identity is invalid"))?;
            source.input_track = source.input_track.and_then(|id| tracks.get(&id).copied());
            ids.insert(source.id, id);
            source.id = id;
        }
        let source_id = |id| {
            ids.get(&id)
                .copied()
                .ok_or(Invalid("copied modulation source is missing"))
        };
        let mut routes = Vec::with_capacity(bank.routes().len());
        for mut route in bank.routes().iter().copied() {
            match &mut route.destination {
                Destination::Device { .. } => {}
                Destination::Modulator { source, .. } => *source = source_id(*source)?,
                Destination::PeerDevice { device, .. } => {
                    let Some(&mapped) = devices.get(device) else {
                        continue;
                    };
                    *device = mapped;
                }
                Destination::Mixer(Mixer::TrackGain(track) | Mixer::TrackPan(track)) => {
                    let Some(&mapped) = tracks.get(track) else {
                        continue;
                    };
                    *track = mapped;
                }
                // Neither returns nor the original Main belong to the imported track.
                Destination::Mixer(_) => continue,
            }
            route.source = source_id(route.source)?;
            route.id = ModulationRouteId::new(self.allocate_id()?)?;
            routes.push(route);
        }
        crate::DeviceModulation::new(sources, routes)
    }

    /// Capture one saved track (including a group's subtree) for this project.
    /// The caller must prepare every returned asset before publishing the edit.
    pub fn prepare_track_transfer(
        &self,
        source: &Project,
        track: TrackId,
        base: &Path,
    ) -> Result<TrackClipboard, Invalid> {
        if source
            .capture_tracks(&TrackSelectionIds::new(&[track])?, false)?
            .assets
            .iter()
            .any(|(id, _)| source.asset_offline(*id))
        {
            return Err(Invalid("relink missing media before importing this track"));
        }
        self.transfer_track(source, track, base, None)
    }

    /// This track, or a group with everything in it, as a project of its own.
    /// It keeps the tempo, meter, tuning and scenes the track was made with.
    /// Sends and connections to other tracks stay behind, as in any transfer.
    /// Relative media is resolved against `base`. Missing media stays listed.
    pub fn track_as_project(&self, track: TrackId, base: &Path) -> Result<Project, Invalid> {
        let mut alone = Project::new(self.sample_rate())?;
        alone.sample_rate_mode = self.sample_rate_mode;
        alone.tempo_map = Arc::clone(&self.tempo_map);
        alone.meter_map = Arc::clone(&self.meter_map);
        alone.tuning = self.tuning;
        let clipboard = alone.transfer_track(self, track, base, None)?;
        let destination = alone.track_destination_before(None)?;
        alone.apply(crate::Command::from(crate::TrackCommand::PasteTracks {
            clipboard: Arc::new(clipboard),
            destination,
        }))?;
        Ok(alone)
    }

    pub(super) fn transfer_track(
        &self,
        source: &Project,
        track: TrackId,
        base: &Path,
        placement: Option<library::Placement>,
    ) -> Result<TrackClipboard, Invalid> {
        let converted;
        let source = if self.sample_rate() == source.sample_rate() {
            source
        } else {
            converted = source.at_sample_rate(self.sample_rate())?;
            &converted
        };
        // Omit unused device assets before remapping or preparing any media.
        let mut stripped;
        let source = if placement.is_some_and(|p| !p.restore_chain) {
            stripped = source.clone();
            let row = stripped.track_mut(track)?;
            row.devices.clear();
            row.out_device_count = 0;
            row.midi_processors.clear();
            row.instrument = None;
            row.instrument_position = None;
            row.frozen = None;
            &stripped
        } else {
            source
        };
        let mut copy = source.capture_tracks(&TrackSelectionIds::new(&[track])?, false)?;
        let mut ids = self.clone();
        let mut assets = BTreeMap::new();
        if self.assets.len().saturating_add(copy.assets.len()) > crate::MAX_ASSETS {
            return Err(Invalid("asset limit reached"));
        }
        for (old, asset) in &mut copy.assets {
            let new = AssetId(ids.allocate_id()?);
            assets.insert(*old, new);
            asset.path = base.join(&asset.path);
            if !asset.path.is_absolute() {
                return Err(Invalid("saved track requires an absolute media folder"));
            }
            asset.id = new;
            *old = new;
        }
        let map = |id: AssetId| {
            assets
                .get(&id)
                .copied()
                .ok_or(Invalid("missing imported asset"))
        };
        let selected: BTreeSet<_> = copy.tracks.iter().map(Track::id).collect();
        copy.external_outputs.clear();
        copy.external_sidechains.clear();
        copy.sidechains.retain(|_, key| selected.contains(key));
        copy.audio.retain(|route| {
            matches!(route.source(), RoutingOwner::Track(id) if selected.contains(&id))
                && selected.contains(&route.destination())
        });
        copy.midi.retain(|route| {
            selected.contains(&route.source()) && selected.contains(&route.destination())
        });
        copy.outputs.retain(|route| match route.destination {
            crate::DeviceOutputDestination::Track(id) => selected.contains(&id),
            crate::DeviceOutputDestination::Main => true,
            crate::DeviceOutputDestination::Return(_) => false,
        });
        // A retained clip names its original placement in the source project.
        // Repeated reads of that placement must share one destination identity.
        // Event and root IDs, in contrast, are local to their event sequence.
        let mut retained = BTreeMap::new();
        let mut map_retained = |id: ClipId| {
            if id.value() == 0 || id.value() >= source.next_identity() {
                return Err(Invalid("invalid retained clip identity in imported track"));
            }
            match retained.entry(id) {
                std::collections::btree_map::Entry::Occupied(entry) => Ok(*entry.get()),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    Ok(*entry.insert(ClipId(ids.allocate_id()?)))
                }
            }
        };
        for track in &mut copy.tracks {
            track.sends.clear();
            track.send_lanes.clear();
            track.focal_ranges = Default::default();
            if matches!(
                track.output_destination,
                TrackOutputDestination::Return(_) | TrackOutputDestination::SendsOnly
            ) {
                track.output_destination = TrackOutputDestination::Default;
            }
            if let Some(frozen) = &mut track.frozen {
                frozen.asset = map(frozen.asset)?;
            }
            for clip in &mut track.content.audio_clips {
                rebind_clip(clip, &map, &mut map_retained)?;
            }
            for device in &mut track.devices {
                rebind_device(device, &map)?;
            }
            for device in &mut track.midi_processors {
                rebind_device(device, &map)?;
            }
            if let Some(binding) = &mut track.instrument {
                binding.edit_detached_devices(|device| rebind_device(device, &map))?;
            }
        }
        for cell in &mut copy.cells {
            if let SessionCellContent::Audio(clip) = &mut cell.content {
                rebind_clip(clip.body_mut(), &map, &mut map_retained)?;
            }
        }
        let mut scenes = Vec::new();
        let mut mapping = BTreeMap::new();
        let used: BTreeSet<_> = copy.cells.iter().map(SessionCell::scene).collect();
        if let Some(last) = source
            .scenes()
            .iter()
            .rposition(|scene| used.contains(&scene.id()))
        {
            for (index, scene) in source.scenes()[..=last].iter().enumerate() {
                let id = if let Some(existing) = self.scenes().get(index) {
                    existing.id()
                } else {
                    let id = SceneId(ids.allocate_id()?);
                    scenes.push(Scene {
                        id,
                        name: scene.name().to_owned(),
                        timeline: None,
                        alternative_origin: None,
                        follow_action: Default::default(),
                        lead_in: None,
                        recall: Default::default(),
                        morph_bars: 0,
                    });
                    id
                };
                mapping.insert(scene.id(), id);
            }
        }
        for cell in &mut copy.cells {
            cell.scene = *mapping
                .get(&cell.scene)
                .ok_or(Invalid("missing imported scene"))?;
        }
        copy.transfer = Some(Transfer {
            placement,
            next_id: self.next_identity(),
            retained_clip_ids: retained.len(),
            scenes,
        });
        Ok(copy)
    }
}

impl TrackClipboard {
    /// Return the device bindings after library chain selection and ID remapping.
    /// Only library items can recover device originals from collected files.
    pub fn library_device_assets(&self) -> Result<BTreeSet<AssetId>, Invalid> {
        if self.transfer.as_ref().and_then(|t| t.placement).is_none() {
            return Ok(BTreeSet::new());
        }
        let ids: BTreeSet<_> = self.tracks.iter().flat_map(track_device_assets).collect();
        if ids.is_empty() {
            return Ok(ids);
        }
        let mut audio = self
            .tracks
            .iter()
            .flat_map(|track| track.clips())
            .flat_map(|clip| clip.referenced_assets())
            .chain(
                self.tracks
                    .iter()
                    .filter_map(|track| track.frozen().map(|f| f.asset)),
            )
            .chain(
                self.cells
                    .iter()
                    .filter_map(|cell| match cell.content() {
                        SessionCellContent::Audio(clip) => Some(clip),
                        _ => None,
                    })
                    .flat_map(crate::SessionAudioClip::referenced_assets),
            );
        if audio.any(|id| ids.contains(&id)) {
            return Err(Invalid(
                "device-original media cannot be used as a clip derivative",
            ));
        }
        Ok(ids)
    }

    pub fn imported_assets(&self) -> impl Iterator<Item = &Asset> {
        self.transfer
            .iter()
            .flat_map(|_| &self.assets)
            .map(|(_, asset)| asset)
    }

    pub(super) fn install_import(&self, project: &mut Project) -> Result<(), Invalid> {
        let Some(transfer) = &self.transfer else {
            return Ok(());
        };
        if transfer.next_id != project.next_identity() {
            return Err(Invalid("track import expired · project changed"));
        }
        for (id, asset) in &self.assets {
            if project.allocate_id()? != id.value()
                || project.assets.insert(*id, asset.clone()).is_some()
            {
                return Err(Invalid("track asset identity conflict"));
            }
        }
        if transfer.retained_clip_ids != 0 {
            project.allocate_id_range(transfer.retained_clip_ids)?;
        }
        for scene in &transfer.scenes {
            if project.allocate_id()? != scene.id().value() {
                return Err(Invalid("track scene identity conflict"));
            }
            project.session.scenes.push(scene.clone());
        }
        Ok(())
    }
}

fn rebind_clip(
    clip: &mut crate::Clip,
    map: &impl Fn(AssetId) -> Result<AssetId, Invalid>,
    map_retained: &mut impl FnMut(ClipId) -> Result<ClipId, Invalid>,
) -> Result<(), Invalid> {
    clip.asset = map(clip.asset)?;
    if clip.has_retained_audio_roots()
        && let Some(edit) = &mut clip.edit
        && let Some(events) = &mut Arc::make_mut(&mut Arc::make_mut(edit).domain).events
    {
        for root in &mut Arc::make_mut(events).sources {
            root.clip.id = map_retained(root.clip.id)?;
            rebind_clip(&mut root.clip, map, map_retained)?;
        }
    }
    Ok(())
}

fn rebind_device(
    device: &mut Device,
    map: &impl Fn(AssetId) -> Result<AssetId, Invalid>,
) -> Result<(), Invalid> {
    let rebind = |state: &NativeDeviceState| {
        let mut refs = state.asset_references().to_vec();
        for reference in &mut refs {
            reference.asset = DeviceAssetKey::new(map(AssetId(reference.asset.value()))?.value())
                .map_err(|_| Invalid("invalid imported device asset"))?;
        }
        state
            .clone()
            .with_asset_references(refs)
            .map_err(|_| Invalid("could not bind imported device media"))
    };
    device.state = rebind(&device.state)?;
    if let Some(other) = &device.comparison {
        device.comparison = Some(DeviceComparison::new(
            other.active(),
            rebind(other.inactive())?,
        ));
    }
    Ok(())
}
