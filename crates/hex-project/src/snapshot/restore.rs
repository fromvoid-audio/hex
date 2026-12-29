//! Restore and validate a `Project` from a current-format `Snapshot`.

use super::restore_session::restore_session;
use super::restore_tracks::restore_tracks;
use super::*;
use crate::edit::name_valid;
use crate::{
    Asset, AssetId, Device, DeviceId, Invalid, MAX_ASSETS, MAX_DEVICES, MAX_DEVICES_PER_TRACK,
    MAX_TRACKS, Project, TrackId, validate_conversion_metadata,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub(super) struct RestoreCtx<'a> {
    pub(super) ids: &'a mut BTreeSet<u64>,
    pub(super) max_id: &'a mut u64,
    pub(super) total_clips: &'a mut usize,
    pub(super) total_devices: &'a mut usize,
    pub(super) total_notes: &'a mut usize,
    pub(super) assets: &'a BTreeMap<AssetId, Asset>,
    pub(super) return_ids: &'a BTreeSet<u64>,
    pub(super) project: &'a Project,
}

pub(super) struct TrackRestoreMaps {
    pub(super) automatic_track_names: BTreeSet<u64>,
    pub(super) retained_source_paths: BTreeSet<u64>,
    pub(super) mixer_automation: BTreeMap<u64, crate::TrackMixerAutomationSnapshot>,
    pub(super) group_device_automation: BTreeMap<u64, Vec<crate::TrackDeviceAutomation>>,
    pub(super) frozen_tracks: BTreeMap<u64, crate::FrozenTrackSnapshot>,
    pub(super) track_io: BTreeMap<u64, crate::TrackIoSnapshot>,
    pub(super) track_midi_processors: BTreeMap<u64, Vec<DeviceSnapshot>>,
    pub(super) mark_type_ids: BTreeSet<u64>,
    pub(super) track_focal_ranges: BTreeMap<u64, Vec<crate::FocalRangeSnapshot>>,
}

impl Project {
    pub fn from_snapshot(mut snapshot: Snapshot) -> Result<Self, Invalid> {
        if snapshot.audio_feeds.len() > crate::MAX_AUDIO_FEEDS
            || snapshot.midi_routes.len() > crate::MAX_MIDI_ROUTES
        {
            return Err(Invalid("authored routing edge limit reached"));
        }
        snapshot.validate_gain_lanes()?;
        let return_feeds = std::mem::take(&mut snapshot.return_feeds);
        let audio_feeds = std::mem::take(&mut snapshot.audio_feeds);
        let midi_routes = std::mem::take(&mut snapshot.midi_routes);
        let sidechains = std::mem::take(&mut snapshot.sidechains);
        let device_output_routes = std::mem::take(&mut snapshot.device_output_routes);
        let automatic_track_names = std::mem::take(&mut snapshot.automatic_track_names);
        let retained_source_paths = std::mem::take(&mut snapshot.retained_source_paths);
        let group_device_entries = std::mem::take(&mut snapshot.group_device_automation);
        let mixer_automation_entries = std::mem::take(&mut snapshot.mixer_automation);
        let frozen_track_entries = std::mem::take(&mut snapshot.frozen_tracks);
        let track_io_entries = std::mem::take(&mut snapshot.track_io);
        let track_midi_processor_entries = std::mem::take(&mut snapshot.track_midi_processors);
        let device_chain_out_section_entries =
            std::mem::take(&mut snapshot.device_chain_out_sections);
        let group_track_limit_entries = std::mem::take(&mut snapshot.group_track_limits);
        let solo_locked_track_entries = std::mem::take(&mut snapshot.solo_locked_tracks);
        let processing_bypassed_track_entries =
            std::mem::take(&mut snapshot.processing_bypassed_tracks);
        let main_processing_bypassed = snapshot.main_processing_bypassed;
        let main_mono = snapshot.main_mono;
        let automation_mode_entries = std::mem::take(&mut snapshot.automation_modes);
        let reference_track_snapshot = snapshot.reference_track.take();
        let track_focal_range_entries = std::mem::take(&mut snapshot.track_focal_ranges);
        if solo_locked_track_entries.len() > MAX_TRACKS
            || solo_locked_track_entries
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(Invalid(
                "solo locked tracks must have unique ascending track ids",
            ));
        }
        let mut solo_locked_tracks_set: BTreeSet<u64> =
            solo_locked_track_entries.into_iter().collect();
        if processing_bypassed_track_entries.len() > MAX_TRACKS
            || processing_bypassed_track_entries
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(Invalid(
                "processing bypassed tracks must have unique ascending track ids",
            ));
        }
        let mut processing_bypassed_tracks_set: BTreeSet<u64> =
            processing_bypassed_track_entries.into_iter().collect();
        if group_track_limit_entries.len() > MAX_TRACKS
            || group_track_limit_entries
                .windows(2)
                .any(|pair| pair[0].track >= pair[1].track)
            || group_track_limit_entries
                .iter()
                .any(|entry| !(1..=crate::MAX_GROUP_TRACK_LIMIT).contains(&entry.limit))
        {
            return Err(Invalid(
                "group track limits must have unique ascending track ids with limits in 1..=999",
            ));
        }
        let mut group_track_limits_map: BTreeMap<u64, u16> = group_track_limit_entries
            .into_iter()
            .map(|entry| (entry.track, entry.limit))
            .collect();
        if device_chain_out_section_entries.len() > MAX_TRACKS + crate::MAX_RETURN_TRACKS + 1
            || device_chain_out_section_entries
                .windows(2)
                .any(|pair| pair[0].owner >= pair[1].owner)
            || device_chain_out_section_entries
                .iter()
                .any(|entry| entry.count == 0)
        {
            return Err(Invalid(
                "device chain out sections must have unique ascending owners with nonzero counts",
            ));
        }
        let mut main_out_device_count = 0usize;
        let mut return_out_device_counts = BTreeMap::new();
        let mut track_out_device_counts = BTreeMap::new();
        for entry in device_chain_out_section_entries {
            match entry.owner {
                crate::DeviceChainOwnerSnapshot::Main => main_out_device_count = entry.count,
                crate::DeviceChainOwnerSnapshot::Return(id) => {
                    return_out_device_counts.insert(id, entry.count);
                }
                crate::DeviceChainOwnerSnapshot::Track(id) => {
                    track_out_device_counts.insert(id, entry.count);
                }
            }
        }
        if automation_mode_entries.len() > crate::MAX_AUTOMATION_MODE_ENTRIES
            || automation_mode_entries
                .windows(2)
                .any(|pair| pair[0].owner >= pair[1].owner)
            || automation_mode_entries
                .iter()
                .any(|entry| entry.mode == crate::AutomationMode::Read)
        {
            return Err(Invalid(
                "automation modes must have unique ascending owners with non-read modes",
            ));
        }
        let mut main_automation_mode = crate::AutomationMode::Read;
        let mut return_automation_modes = BTreeMap::new();
        let mut track_automation_modes = BTreeMap::new();
        for entry in automation_mode_entries {
            match entry.owner {
                crate::AutomationModeOwnerSnapshot::Main => main_automation_mode = entry.mode,
                crate::AutomationModeOwnerSnapshot::Return(id) => {
                    return_automation_modes.insert(id, entry.mode);
                }
                crate::AutomationModeOwnerSnapshot::Track(id) => {
                    track_automation_modes.insert(id, entry.mode);
                }
            }
        }
        if track_focal_range_entries.len() > MAX_TRACKS
            || track_focal_range_entries
                .windows(2)
                .any(|pair| pair[0].track >= pair[1].track)
        {
            return Err(Invalid(
                "track focal range entries must have unique ascending track ids",
            ));
        }
        let track_focal_ranges_map: BTreeMap<u64, Vec<crate::FocalRangeSnapshot>> =
            track_focal_range_entries
                .into_iter()
                .map(|entry| (entry.track, entry.ranges))
                .collect();
        if track_midi_processor_entries.len() > MAX_TRACKS * crate::MAX_MIDI_PROCESSORS_PER_TRACK
            || track_midi_processor_entries
                .windows(2)
                .any(|pair| pair[0].track > pair[1].track)
        {
            return Err(Invalid(
                "track midi processor entries must have ascending track ids",
            ));
        }
        let mut track_midi_processor_map: BTreeMap<u64, Vec<DeviceSnapshot>> = BTreeMap::new();
        for entry in track_midi_processor_entries {
            let chain = track_midi_processor_map.entry(entry.track).or_default();
            if chain.len() >= crate::MAX_MIDI_PROCESSORS_PER_TRACK {
                return Err(Invalid("track midi processor limit reached"));
            }
            chain.push(entry.device);
        }
        if group_device_entries
            .windows(2)
            .any(|pair| (pair[0].track, pair[0].device) >= (pair[1].track, pair[1].device))
        {
            return Err(Invalid(
                "group device automation must have unique ascending owners",
            ));
        }
        let mut group_device_automation = BTreeMap::<u64, Vec<_>>::new();
        for entry in group_device_entries {
            group_device_automation
                .entry(entry.track)
                .or_default()
                .push(crate::TrackDeviceAutomation {
                    device: DeviceId(entry.device),
                    lanes: entry.lanes,
                });
        }
        if mixer_automation_entries.len() > MAX_TRACKS
            || mixer_automation_entries
                .windows(2)
                .any(|pair| pair[0].track >= pair[1].track)
        {
            return Err(Invalid(
                "mixer automation entries must have unique ascending track ids",
            ));
        }
        let mixer_automation_map: BTreeMap<u64, crate::TrackMixerAutomationSnapshot> =
            mixer_automation_entries
                .into_iter()
                .map(|entry| (entry.track, entry))
                .collect();
        if frozen_track_entries.len() > MAX_TRACKS
            || frozen_track_entries
                .windows(2)
                .any(|pair| pair[0].track >= pair[1].track)
        {
            return Err(Invalid(
                "frozen tracks must have unique ascending track ids",
            ));
        }
        let frozen_tracks_map: BTreeMap<u64, crate::FrozenTrackSnapshot> = frozen_track_entries
            .into_iter()
            .map(|entry| (entry.track, entry))
            .collect();
        if track_io_entries.len() > MAX_TRACKS
            || track_io_entries
                .windows(2)
                .any(|pair| pair[0].track >= pair[1].track)
        {
            return Err(Invalid(
                "track io entries must have unique ascending track ids",
            ));
        }
        let track_io_map: BTreeMap<u64, crate::TrackIoSnapshot> = track_io_entries
            .into_iter()
            .map(|entry| (entry.track, entry))
            .collect();
        if retained_source_paths.len() > MAX_TRACKS
            || retained_source_paths
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(Invalid(
                "retained source paths must be unique ascending track ids",
            ));
        }
        let retained_source_paths: BTreeSet<u64> = retained_source_paths.into_iter().collect();
        if automatic_track_names.len() > MAX_TRACKS
            || automatic_track_names
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(Invalid(
                "automatic track names must be unique ascending track ids",
            ));
        }
        let automatic_track_names: BTreeSet<u64> = automatic_track_names.into_iter().collect();
        let mut project = Project::new(snapshot.sample_rate)?;
        project.sample_rate_mode = snapshot.sample_rate_mode;
        project.tuning = snapshot.tuning;
        project.import_provenance = snapshot.import_provenance;
        project.tempo_map =
            crate::TempoMap::new(snapshot.sample_rate, snapshot.tempo_points)?.into();
        project.meter_map = std::sync::Arc::new(crate::MeterMap::new(snapshot.meter_points)?);
        if snapshot.next_id == 0 {
            return Err(Invalid("next project id must be nonzero"));
        }
        if snapshot.assets.len() > MAX_ASSETS {
            return Err(Invalid("asset limit reached"));
        }
        if snapshot.tracks.len() > MAX_TRACKS {
            return Err(Invalid("track limit reached"));
        }
        if snapshot.return_tracks.len() > crate::MAX_RETURN_TRACKS {
            return Err(Invalid("return track limit reached"));
        }
        if snapshot.session.scenes.len() > crate::MAX_SCENES {
            return Err(Invalid("scene limit reached"));
        }
        if snapshot.session.cells.len() > crate::MAX_SESSION_CELLS {
            return Err(Invalid("session cell limit reached"));
        }
        if !snapshot.master_gain.is_finite() || !(0.0..=2.0).contains(&snapshot.master_gain) {
            return Err(Invalid("master gain must be finite and within 0..2"));
        }
        let target_gain_db = snapshot
            .target_gain_db
            .map(crate::validate_target_gain_db)
            .transpose()?;

        let mut ids = BTreeSet::new();
        let mut max_id = 0_u64;
        let (aliases, alias_note_count) =
            crate::clip_alias::ClipAliases::from_snapshot(snapshot.aliases, &mut ids, &mut max_id)?;
        project.aliases = std::sync::Arc::new(aliases);
        if snapshot.arrangement_sections.len() > crate::MAX_ARRANGEMENT_SECTIONS {
            return Err(Invalid("arrangement section limit reached"));
        }
        for section in snapshot.arrangement_sections {
            insert_id(section.id, &mut ids, &mut max_id)?;
            project
                .arrangement_sections
                .push(crate::arrangement_sections::from_snapshot(section)?);
        }
        crate::arrangement_sections::validate(&project.arrangement_sections, project.tempo_map())?;
        project.auto_first_section = crate::arrangement_sections::auto_first::from_snapshot(
            snapshot.auto_first_section,
            &project.arrangement_sections,
        )?;
        if snapshot.arrangement_locators.len() > crate::MAX_ARRANGEMENT_LOCATORS {
            return Err(Invalid("arrangement locator limit reached"));
        }
        let mut locators = Vec::with_capacity(snapshot.arrangement_locators.len());
        for locator in snapshot.arrangement_locators {
            insert_id(locator.id, &mut ids, &mut max_id)?;
            locators.push(crate::arrangement_locators::from_snapshot(locator)?);
        }
        crate::arrangement_locators::validate(&locators, project.tempo_map())?;
        project.arrangement_locators = Arc::new(locators);
        crate::arrangement_locators::validate_markers(
            &snapshot.review_markers,
            project.tempo_map(),
        )?;
        project.review_markers = Arc::new(snapshot.review_markers);
        if snapshot.mark_types.len() > crate::MAX_MARK_TYPES {
            return Err(Invalid("mark type limit reached"));
        }
        let mut mark_types = Vec::with_capacity(snapshot.mark_types.len());
        let mut mark_type_ids = BTreeSet::from([crate::MarkTypeId::MUTE.value()]);
        for mark_type in snapshot.mark_types {
            insert_id(mark_type.id, &mut ids, &mut max_id)?;
            mark_type_ids.insert(mark_type.id);
            mark_types.push(crate::focal_points::from_mark_type_snapshot(mark_type)?);
        }
        if snapshot.tag_colors.len() > crate::MAX_PROJECT_TAG_COLORS {
            return Err(Invalid("too many project tag colors"));
        }
        project.tag_colors = Arc::new(snapshot.tag_colors);
        project.mark_types = Arc::new(mark_types);
        let mut assets = BTreeMap::new();
        for asset in snapshot.assets {
            insert_id(asset.id, &mut ids, &mut max_id)?;
            if asset.path.as_os_str().is_empty() {
                return Err(Invalid("media needs a path and frames"));
            }
            validate_conversion_metadata(
                asset.source_frames,
                asset.source_sample_rate,
                asset.playback_frames,
                snapshot.sample_rate,
                asset.conversion_version,
            )?;
            let id = AssetId(asset.id);
            assets.insert(
                id,
                Asset {
                    original_source: asset.original_source,
                    source_fingerprint: asset.source_fingerprint,
                    id,
                    path: asset.path,
                    source_sample_rate: asset.source_sample_rate,
                    source_frames: asset.source_frames,
                    playback_frames: asset.playback_frames,
                    conversion_version: asset.conversion_version,
                },
            );
        }

        let mut total_clips = 0_usize;
        if snapshot.main_devices.len() > MAX_DEVICES_PER_TRACK {
            return Err(Invalid("main device limit reached"));
        }
        let mut main_devices = Vec::with_capacity(snapshot.main_devices.len());
        for device in snapshot.main_devices {
            insert_id(device.id, &mut ids, &mut max_id)?;
            main_devices.push(Device {
                combined_automation: None,
                modulation: device.modulation,
                parent: device.parent.map(DeviceId),
                automation: device.automation,
                comparison: device.comparison,
                id: DeviceId(device.id),
                state: device.state,
                bypassed: device.bypassed,
            });
        }
        let mut total_devices = main_devices.len();
        if snapshot.native_sources.len() > crate::MAX_NATIVE_SOURCES {
            return Err(Invalid("native source limit reached"));
        }
        for source in snapshot.native_sources {
            insert_id(source.id, &mut ids, &mut max_id)?;
            crate::native_sources::validate_chain(
                &source.name,
                source.devices.len(),
                source.instrument_index,
            )?;
            let mut devices = Vec::with_capacity(source.devices.len());
            for device in source.devices {
                insert_id(device.id, &mut ids, &mut max_id)?;
                total_devices = total_devices
                    .checked_add(1)
                    .ok_or(Invalid("device count overflow"))?;
                if total_devices > MAX_DEVICES {
                    return Err(Invalid("project device limit reached"));
                }
                if let Some(comparison) = &device.comparison {
                    comparison.validate(&device.state)?;
                }
                devices.push(Device {
                    combined_automation: None,
                    modulation: device.modulation,
                    parent: device.parent.map(DeviceId),
                    automation: device.automation,
                    id: DeviceId(device.id),
                    state: device.state,
                    bypassed: device.bypassed,
                    comparison: device.comparison,
                });
            }
            project.native_sources.push(crate::NativeSource::from_parts(
                crate::SourceId(source.id),
                source.name,
                devices,
                source.instrument_index,
                source.receiver.map(TrackId),
            )?);
        }
        let mut total_notes = alias_note_count;
        let mut return_ids = BTreeSet::new();
        let mut returns = Vec::with_capacity(snapshot.return_tracks.len());
        for return_track in snapshot.return_tracks {
            insert_id(return_track.id, &mut ids, &mut max_id)?;
            return_ids.insert(return_track.id);
            name_valid(&return_track.name)?;
            if !return_track.gain.is_finite() || !(0.0..=2.0).contains(&return_track.gain) {
                return Err(Invalid("gain must be finite and within 0..2"));
            }
            if return_track.devices.len() > MAX_DEVICES_PER_TRACK {
                return Err(Invalid("return device limit reached"));
            }
            let mut devices = Vec::with_capacity(return_track.devices.len());
            for device in return_track.devices {
                insert_id(device.id, &mut ids, &mut max_id)?;
                total_devices = total_devices
                    .checked_add(1)
                    .ok_or(Invalid("device count overflow"))?;
                if total_devices > MAX_DEVICES {
                    return Err(Invalid("project device limit reached"));
                }
                devices.push(Device {
                    combined_automation: None,
                    modulation: device.modulation,
                    parent: device.parent.map(DeviceId),
                    automation: device.automation,
                    comparison: device.comparison,
                    id: DeviceId(device.id),
                    state: device.state,
                    bypassed: device.bypassed,
                });
            }
            let out_device_count = return_out_device_counts
                .remove(&return_track.id)
                .unwrap_or(0);
            if out_device_count > devices.len() {
                return Err(Invalid("return out section count exceeds device count"));
            }
            let automation_mode = return_automation_modes
                .remove(&return_track.id)
                .unwrap_or(crate::AutomationMode::Read);
            returns.push(crate::ReturnTrack {
                id: crate::ReturnId(return_track.id),
                name: return_track.name,
                gain: return_track.gain,
                muted: return_track.muted,
                pre_fader: return_track.pre_fader,
                devices: devices.into(),
                out_device_count,
                automation_mode,
            });
        }
        if !return_out_device_counts.is_empty() {
            return Err(Invalid("return out section owner is missing"));
        }
        if !return_automation_modes.is_empty() {
            return Err(Invalid("return automation mode owner is missing"));
        }

        let mut ctx = RestoreCtx {
            ids: &mut ids,
            max_id: &mut max_id,
            total_clips: &mut total_clips,
            total_devices: &mut total_devices,
            total_notes: &mut total_notes,
            assets: &assets,
            return_ids: &return_ids,
            project: &project,
        };
        let tracks = restore_tracks(
            snapshot.tracks,
            &mut ctx,
            TrackRestoreMaps {
                automatic_track_names,
                retained_source_paths,
                mixer_automation: mixer_automation_map,
                group_device_automation,
                frozen_tracks: frozen_tracks_map,
                track_io: track_io_map,
                track_midi_processors: track_midi_processor_map,
                mark_type_ids,
                track_focal_ranges: track_focal_ranges_map,
            },
        )?;
        let mut session = restore_session(
            snapshot.session,
            snapshot.scene_follow_actions,
            snapshot.clip_follow_actions,
            snapshot.scene_lead_ins,
            snapshot.console_pads,
            &tracks,
            &mut ctx,
        )?;
        crate::session::scene_recall::restore(&mut session, snapshot.scene_recalls)?;
        if snapshot.next_id <= max_id {
            return Err(Invalid("next project id must exceed all existing ids"));
        }
        project.next_id = snapshot.next_id;
        project.assets = assets.into();
        project.tracks = tracks.into();
        project.returns = returns.into();
        if main_out_device_count > main_devices.len() {
            return Err(Invalid("main out section count exceeds device count"));
        }
        project.main_devices = main_devices.into();
        project.main_out_device_count = main_out_device_count;
        for track in &mut *project.tracks {
            if let Some(count) = track_out_device_counts.remove(&track.id.value()) {
                if count > track.devices.len() {
                    return Err(Invalid("track out section count exceeds device count"));
                }
                track.out_device_count = count;
            }
            if let Some(limit) = group_track_limits_map.remove(&track.id.value()) {
                if !track.is_group() {
                    return Err(Invalid("group track limit requires a group track"));
                }
                track.group_track_limit = Some(limit);
            }
            if solo_locked_tracks_set.remove(&track.id.value()) {
                track.solo_locked = true;
            }
            if processing_bypassed_tracks_set.remove(&track.id.value()) {
                track.processing_bypassed = true;
            }
            if let Some(mode) = track_automation_modes.remove(&track.id.value()) {
                track.automation_mode = mode;
            }
        }
        if !track_out_device_counts.is_empty() {
            return Err(Invalid("track out section owner is missing"));
        }
        if !group_track_limits_map.is_empty() {
            return Err(Invalid("group track limit owner is missing"));
        }
        if !solo_locked_tracks_set.is_empty() {
            return Err(Invalid("solo locked track owner is missing"));
        }
        if !processing_bypassed_tracks_set.is_empty() {
            return Err(Invalid("processing bypassed track owner is missing"));
        }
        if !track_automation_modes.is_empty() {
            return Err(Invalid("track automation mode owner is missing"));
        }
        project.main_processing_bypassed = main_processing_bypassed;
        project.main_mono = main_mono;
        project.main_automation_mode = main_automation_mode;
        project.reference_track = reference_track_snapshot
            .map(|entry| entry.into_track(&project.assets).map(Box::new))
            .transpose()?;
        project.session = session.into();
        project.loop_region = snapshot.loop_region;
        project.master_gain = snapshot.master_gain;
        project.target_gain_db = target_gain_db;
        project.automation_write_style = snapshot.automation_write_style;
        project.groove_pool = snapshot.groove_pool;
        project.validate_groove_links()?;
        if (snapshot.metronome_settings.sound == crate::MetronomeSound::Custom)
            != snapshot
                .scene_metronome
                .as_ref()
                .is_some_and(crate::SceneMetronome::selected)
        {
            return Err(crate::Invalid(
                "metronome selection does not match the saved scene",
            ));
        }
        project.metronome_settings = snapshot.metronome_settings;
        project.scene_metronome = snapshot.scene_metronome;
        for track in project.tracks() {
            for device in track
                .devices()
                .iter()
                .chain(track.instrument())
                .chain(track.midi_processors())
            {
                if let Some(comparison) = device.comparison() {
                    comparison.validate(device.state())?;
                }
            }
        }
        for track in project.return_tracks() {
            for device in track.devices() {
                if let Some(comparison) = device.comparison() {
                    comparison.validate(device.state())?;
                }
            }
        }
        for device in project.main_devices() {
            if let Some(comparison) = device.comparison() {
                comparison.validate(device.state())?;
            }
        }
        std::sync::Arc::clone(&project.aliases).validate_and_bind(&mut project)?;
        project.validate_retained_audio_roots()?;
        project.validate_device_asset_references()?;
        project.validate_reference_track()?;
        project.validate_device_automation()?;
        project.validate_device_modulation()?;
        for clip in project
            .tracks()
            .iter()
            .flat_map(|track| track.clips())
            .chain(
                project
                    .scene_lanes()
                    .flat_map(crate::TrackContent::audio_clips),
            )
        {
            if let Some(edit) = &clip.edit {
                let frames = project
                    .asset(clip.asset)
                    .ok_or(Invalid("audio domain media missing"))?
                    .playback_frames();
                edit.validate(clip, project.tempo_map(), frames)?;
            }
        }
        project.validate_serial_units()?;
        validate_out_section_boundaries(&project)?;
        project.validate_source_bindings()?;
        if !return_feeds.is_empty() || !audio_feeds.is_empty() || !midi_routes.is_empty() {
            let routing = crate::RoutingSnapshotSlices {
                next_id: project.next_id,
                return_feeds: &return_feeds,
                audio_feeds: &audio_feeds,
                midi_routes: &midi_routes,
            };
            project.routing = project.validate_return_feeds_only(&routing, &ids)?.into();
            project.adopt_playable_snapshot_with_ids(&routing, &ids)?;
        } else if project.has_custom_track_io() {
            project.validate_playable_routes()?;
        }
        project.validate_track_hierarchy()?;
        if !sidechains.is_empty() {
            project.adopt_sidechains(sidechains)?;
        }
        if !device_output_routes.is_empty() {
            project.adopt_device_output_routes(device_output_routes)?;
        }
        project.validate_arrangement_occupancy()?;
        project.validate_midi_volumes()?;
        project.track_sounds = Arc::new(snapshot.track_sounds);
        project.validate_track_sounds()?;
        Ok(project)
    }
}

pub(super) fn validate_out_section_boundaries(project: &Project) -> Result<(), Invalid> {
    if project.main_out_device_count > 0 {
        let split = project.main_out_section_start();
        if project.main_devices[split].parent().is_some() {
            return Err(Invalid(
                "main out section boundary cannot split a nested device unit",
            ));
        }
    }
    for ret in project.return_tracks() {
        if ret.out_device_count > 0 {
            let split = ret.out_section_start();
            if ret.devices[split].parent().is_some() {
                return Err(Invalid(
                    "return out section boundary cannot split a nested device unit",
                ));
            }
        }
    }
    for track in project.tracks() {
        let split = track.out_section_start();
        if track.out_device_count > 0 && track.devices[split].parent().is_some() {
            return Err(Invalid(
                "track out section boundary cannot split a nested device unit",
            ));
        }
        if track
            .instrument_position
            .is_some_and(|position| position > split)
        {
            return Err(Invalid("instrument cannot be placed in the out section"));
        }
    }
    Ok(())
}
