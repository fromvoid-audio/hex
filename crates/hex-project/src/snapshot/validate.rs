//! Zero-clone in-place validation of [`Project`] invariants.
//!
//! Enforces the same structural, identity, reference, limit, and routing
//! invariants as [`Project::from_snapshot`] without constructing a throwaway
//! [`Snapshot`] or deep-cloning tracks, clips, notes, devices, or assets.

use super::insert_id;
use super::restore::validate_out_section_boundaries;
use crate::edit::{interval_valid, name_valid};
use crate::{
    Invalid, MAX_ASSETS, MAX_CLIPS, MAX_DEVICES, MAX_DEVICES_PER_TRACK, MAX_TRACKS, Project,
    RoutingEdge, RoutingOwner, RoutingSignal, TrackKind, validate_conversion_metadata,
};
use std::collections::{BTreeMap, BTreeSet};

impl Project {
    fn validate_content(
        &self,
        content: &crate::TrackContent,
        ids: &mut BTreeSet<u64>,
        max_id: &mut u64,
        total_clips: &mut usize,
        total_notes: &mut usize,
    ) -> Result<(), Invalid> {
        let audio_clips = content.audio_clips();
        let midi_clips = content.midi_clips();
        let track_clip_count = audio_clips
            .len()
            .checked_add(midi_clips.len())
            .ok_or(Invalid("clip count overflow"))?;
        *total_clips = total_clips
            .checked_add(track_clip_count)
            .ok_or(Invalid("clip count overflow"))?;
        if *total_clips > MAX_CLIPS {
            return Err(Invalid("clip limit reached"));
        }
        for clip in audio_clips {
            insert_id(clip.id.value(), ids, max_id)?;
            name_valid(clip.name())?;
            let media = self
                .assets
                .get(&clip.asset)
                .ok_or(Invalid("clip media reference is missing"))?;
            interval_valid(
                clip.start,
                clip.duration,
                clip.source_offset,
                clip.source_length,
                media,
            )?;
            clip.fade.validate_segment(clip.duration)?;
            if (clip.looping && clip.source_phase >= clip.source_length)
                || (!clip.looping && clip.source_phase != 0)
            {
                return Err(Invalid("clip source phase is outside its source interval"));
            }
            if let Some(edit) = &clip.edit {
                edit.validate(clip, self.tempo_map(), media.playback_frames())?;
            }
        }
        for clip in midi_clips {
            insert_id(clip.id.value(), ids, max_id)?;
            name_valid(clip.name())?;
            let source = &clip.source;
            let source_length = source.content.source_length;
            crate::midi::validate_clip(clip.start, clip.length)?;
            crate::midi::validate_source_boundary(
                source_length,
                source.source_start,
                source.loop_start,
                source.loop_end,
                source.looping,
                source.one_shot_boundary,
            )?;
            if let Some(alias_content) = self.aliases.midi_content(clip.id)? {
                if *alias_content != *source.content {
                    return Err(Invalid("alias midi member contradicts source"));
                }
            } else {
                validate_inline_midi_content(&source.content, ids, max_id, total_notes)?;
            }
            clip.volume.validate_source_length(source_length)?;
            clip.playback_offset
                .raw()
                .checked_add(clip.length.raw())
                .ok_or(Invalid("midi playback window end overflow"))?;
            if let Some(view) = clip.content_view
                && view.length()? != clip.length.raw()
            {
                return Err(Invalid("midi content window differs from placement"));
            }
        }

        Ok(())
    }
}
impl Project {
    /// Validate every current-format [`Project`] invariant in place without
    /// cloning the project or constructing a throwaway [`Snapshot`].
    pub fn validate_in_place(&self) -> Result<(), Invalid> {
        self.validate_track_sounds()?;
        if !hex_lattice_contract::is_supported_device_sample_rate(self.sample_rate) {
            return Err(Invalid("project sample rate must be 8000..192000 hz"));
        }
        if self.tempo_map.sample_rate() != self.sample_rate {
            return Err(Invalid("tempo map sample rate differs from project"));
        }
        if self.next_id == 0 {
            return Err(Invalid("next project id must be nonzero"));
        }
        if self.audio_feeds.len() > crate::MAX_AUDIO_FEEDS
            || self.midi_routes.len() > crate::MAX_MIDI_ROUTES
        {
            return Err(Invalid("authored routing edge limit reached"));
        }
        if self.routing.len() > crate::MAX_RETURN_FEEDS {
            return Err(Invalid("return feed limit reached"));
        }
        if self.sidechains.len() > crate::MAX_SIDECHAIN_ROUTES {
            return Err(Invalid("sidechain route limit reached"));
        }
        if self.device_output_routes.len() > crate::MAX_DEVICE_OUTPUT_ROUTES {
            return Err(Invalid("device output route limit reached"));
        }
        if self.assets.len() > MAX_ASSETS {
            return Err(Invalid("asset limit reached"));
        }
        if self.tracks.len() > MAX_TRACKS {
            return Err(Invalid("track limit reached"));
        }
        if self.returns.len() > crate::MAX_RETURN_TRACKS {
            return Err(Invalid("return track limit reached"));
        }
        if self.session.scenes.len() > crate::MAX_SCENES {
            return Err(Invalid("scene limit reached"));
        }
        if self.session.cells.len() > crate::MAX_SESSION_CELLS {
            return Err(Invalid("session cell limit reached"));
        }
        if !self.master_gain.is_finite() || !(0.0..=2.0).contains(&self.master_gain) {
            return Err(Invalid("master gain must be finite and within 0..2"));
        }
        if let Some(target_gain_db) = self.target_gain_db {
            crate::validate_target_gain_db(target_gain_db)?;
        }

        // Gain lanes across all tracks.
        let mut gain_units = 0_usize;
        for track in self.tracks.iter() {
            let count = crate::validate_gain_lane_parts(
                &track.gain_lane.base,
                &track.gain_lane.spans,
                track.gain_lane.recording_epoch,
            )?;
            for span in &track.gain_lane.spans {
                if span.context.sample_rate != self.sample_rate {
                    return Err(Invalid(
                        "gain touch context sample rate differs from project",
                    ));
                }
            }
            gain_units = gain_units
                .checked_add(count)
                .ok_or(Invalid("gain lane count overflow"))?;
            if gain_units > crate::MAX_GAIN_POINTS {
                return Err(Invalid("project gain lane limit reached"));
            }
        }

        let mut ids = BTreeSet::new();
        let mut max_id = 0_u64;

        // Clip aliases (sources, notes, and membership).
        let alias_note_count = self.aliases.validate_in_place(&mut ids, &mut max_id)?;

        // Arrangement sections and auto-first state.
        if self.arrangement_sections.len() > crate::MAX_ARRANGEMENT_SECTIONS {
            return Err(Invalid("arrangement section limit reached"));
        }
        for section in self.arrangement_sections.iter() {
            insert_id(section.id.value(), &mut ids, &mut max_id)?;
            name_valid(&section.name)?;
        }
        crate::arrangement_sections::validate(&self.arrangement_sections, self.tempo_map())?;
        crate::arrangement_sections::auto_first::from_snapshot(
            self.auto_first_section.into(),
            &self.arrangement_sections,
        )?;

        // Arrangement locators.
        if self.arrangement_locators.len() > crate::MAX_ARRANGEMENT_LOCATORS {
            return Err(Invalid("arrangement locator limit reached"));
        }
        for locator in self.arrangement_locators.iter() {
            insert_id(locator.id().value(), &mut ids, &mut max_id)?;
            if let Some(name) = locator.name() {
                name_valid(name)?;
            }
        }
        crate::arrangement_locators::validate(&self.arrangement_locators, self.tempo_map())?;
        crate::arrangement_locators::validate_markers(self.review_markers(), self.tempo_map())?;

        // Tag palette and mark types.
        if self.tag_colors.len() > crate::MAX_PROJECT_TAG_COLORS {
            return Err(Invalid("too many project tag colors"));
        }
        if self.mark_types.len() > crate::MAX_MARK_TYPES {
            return Err(Invalid("mark type limit reached"));
        }
        let mut mark_type_ids = BTreeSet::from([crate::MarkTypeId::MUTE.value()]);
        for mark_type in self.mark_types.iter() {
            insert_id(mark_type.id().value(), &mut ids, &mut max_id)?;
            name_valid(mark_type.name())?;
            mark_type_ids.insert(mark_type.id().value());
        }

        // Assets.
        for (&asset_id, asset) in self.assets.iter() {
            if asset.id != asset_id {
                return Err(Invalid("asset map key differs from asset id"));
            }
            insert_id(asset.id.value(), &mut ids, &mut max_id)?;
            if asset.path.as_os_str().is_empty() {
                return Err(Invalid("media needs a path and frames"));
            }
            validate_conversion_metadata(
                asset.source_frames,
                asset.source_sample_rate,
                asset.playback_frames,
                self.sample_rate,
                asset.conversion_version,
            )?;
        }

        // Main devices.
        if self.main_devices.len() > MAX_DEVICES_PER_TRACK {
            return Err(Invalid("main device limit reached"));
        }
        if self.main_out_device_count > self.main_devices.len() {
            return Err(Invalid("main out section count exceeds device count"));
        }
        for device in self.main_devices.iter() {
            insert_id(device.id.value(), &mut ids, &mut max_id)?;
            if let Some(comparison) = device.comparison() {
                comparison.validate(device.state())?;
            }
        }
        let mut total_devices = self.main_devices.len();

        // Native sources.
        if self.native_sources.len() > crate::MAX_NATIVE_SOURCES {
            return Err(Invalid("native source limit reached"));
        }
        for source in self.native_sources.iter() {
            insert_id(source.id().value(), &mut ids, &mut max_id)?;
            crate::native_sources::validate_chain(
                source.name(),
                source.devices().count(),
                source.instrument_index(),
            )?;
            for device in source.devices() {
                insert_id(device.id.value(), &mut ids, &mut max_id)?;
                total_devices = total_devices
                    .checked_add(1)
                    .ok_or(Invalid("device count overflow"))?;
                if total_devices > MAX_DEVICES {
                    return Err(Invalid("project device limit reached"));
                }
                if let Some(comparison) = device.comparison() {
                    comparison.validate(device.state())?;
                }
            }
        }

        // Return tracks.
        let mut return_ids = BTreeSet::new();
        for ret in self.returns.iter() {
            insert_id(ret.id.value(), &mut ids, &mut max_id)?;
            return_ids.insert(ret.id.value());
            name_valid(&ret.name)?;
            if !ret.gain.is_finite() || !(0.0..=2.0).contains(&ret.gain) {
                return Err(Invalid("gain must be finite and within 0..2"));
            }
            if ret.devices.len() > MAX_DEVICES_PER_TRACK {
                return Err(Invalid("return device limit reached"));
            }
            if ret.out_device_count > ret.devices.len() {
                return Err(Invalid("return out section count exceeds device count"));
            }
            for device in ret.devices.iter() {
                insert_id(device.id.value(), &mut ids, &mut max_id)?;
                total_devices = total_devices
                    .checked_add(1)
                    .ok_or(Invalid("device count overflow"))?;
                if total_devices > MAX_DEVICES {
                    return Err(Invalid("project device limit reached"));
                }
                if let Some(comparison) = device.comparison() {
                    comparison.validate(device.state())?;
                }
            }
        }

        // Tracks, clips, devices, sends, mixer automation, frozen, io, focal ranges.
        let mut total_clips = 0_usize;
        let mut total_notes = alias_note_count;
        let mut total_mixer_points = 0_usize;
        for track in self.tracks.iter() {
            insert_id(track.id.value(), &mut ids, &mut max_id)?;
            name_valid(&track.name)?;
            if !track.gain.is_finite() || !(0.0..=2.0).contains(&track.gain) {
                return Err(Invalid("gain must be finite and within 0..2"));
            }
            if !track.balance.is_finite() || !(-1.0..=1.0).contains(&track.balance) {
                return Err(Invalid("balance must be finite and within -1..1"));
            }
            if track.devices.len() > MAX_DEVICES_PER_TRACK {
                return Err(Invalid("track device limit reached"));
            }
            if track.out_device_count > track.devices.len() {
                return Err(Invalid("track out section count exceeds device count"));
            }
            if let Some(limit) = track.group_track_limit {
                if !track.is_group() {
                    return Err(Invalid("group track limit requires a group track"));
                }
                if !(1..=crate::MAX_GROUP_TRACK_LIMIT).contains(&limit) {
                    return Err(Invalid("group track limit must be between 1 and 999"));
                }
            }
            match (track.instrument(), track.instrument_position) {
                (Some(_), Some(position)) if position <= track.devices.len() => {}
                (None, None) => {}
                (Some(_), Some(_)) => {
                    return Err(Invalid("instrument position exceeds effect count"));
                }
                (Some(_), None) => {
                    return Err(Invalid("instrument position is missing"));
                }
                (None, Some(_)) => {
                    return Err(Invalid("instrument position exists without instrument"));
                }
            }
            total_devices = total_devices
                .checked_add(track.devices.len())
                .ok_or(Invalid("device count overflow"))?;
            if total_devices > MAX_DEVICES {
                return Err(Invalid("project device limit reached"));
            }
            for device in &track.devices {
                insert_id(device.id.value(), &mut ids, &mut max_id)?;
                if let Some(comparison) = device.comparison() {
                    comparison.validate(device.state())?;
                }
            }
            if let Some(instrument) = track.instrument() {
                let source = self
                    .native_sources
                    .iter()
                    .find(|source| source.instrument().id() == instrument.id())
                    .ok_or(Invalid("track instrument has no retained source"))?;
                let expected = source.instrument();
                if expected.automation() != instrument.automation()
                    || expected.modulation() != instrument.modulation()
                    || expected.state() != instrument.state()
                    || expected.bypassed() != instrument.bypassed()
                    || expected.comparison() != instrument.comparison()
                {
                    return Err(Invalid(
                        "track instrument projection differs from retained source",
                    ));
                }
                if let Some(comparison) = instrument.comparison() {
                    comparison.validate(instrument.state())?;
                }
            }
            if !track.midi_processors().is_empty() && track.kind == TrackKind::Group {
                return Err(Invalid("group tracks cannot host a midi processor"));
            }
            if track.midi_processors().len() > crate::MAX_MIDI_PROCESSORS_PER_TRACK {
                return Err(Invalid("track midi processor limit reached"));
            }
            for midi_processor in track.midi_processors() {
                if midi_processor.parent().is_some() {
                    return Err(Invalid("midi processor must be a serial root"));
                }
                total_devices = total_devices
                    .checked_add(1)
                    .ok_or(Invalid("device count overflow"))?;
                if total_devices > MAX_DEVICES {
                    return Err(Invalid("project device limit reached"));
                }
                insert_id(midi_processor.id.value(), &mut ids, &mut max_id)?;
                if let Some(comparison) = midi_processor.comparison() {
                    comparison.validate(midi_processor.state())?;
                }
            }
            if track.kind == TrackKind::Group
                && track.input_monitoring != crate::InputMonitoring::Auto
            {
                return Err(Invalid("group tracks do not support input monitoring"));
            }
            if let Some(frozen) = &track.frozen {
                if track.kind == TrackKind::Group {
                    return Err(Invalid("group tracks cannot be frozen directly"));
                }
                frozen.validate(&self.assets)?;
            }
            crate::group_output_mute::validate_ranges(track.kind, &track.group_output_mutes)?;
            crate::focal_points::validate_ranges(&track.focal_ranges, &mark_type_ids)?;
            crate::track_tags::validate_slice(&track.tags)?;

            self.validate_content(
                &track.content,
                &mut ids,
                &mut max_id,
                &mut total_clips,
                &mut total_notes,
            )?;

            if track.sends.len() > crate::MAX_RETURN_SENDS_PER_TRACK {
                return Err(Invalid("track return send limit reached"));
            }
            let mut send_targets = BTreeSet::new();
            for send in &track.sends {
                if !return_ids.contains(&send.return_track.value()) {
                    return Err(Invalid("send return target is missing"));
                }
                if !send_targets.insert(send.return_track.value()) {
                    return Err(Invalid("track return send targets must be unique"));
                }
                if !send.gain.is_finite() || !(0.0..=2.0).contains(&send.gain) || send.gain == 0.0 {
                    return Err(Invalid(
                        "send gain must be finite, nonzero, and within 0..2",
                    ));
                }
            }
            if track.send_lanes.len() > crate::MAX_RETURN_SENDS_PER_TRACK
                || track
                    .send_lanes
                    .windows(2)
                    .any(|pair| pair[0].0.value() >= pair[1].0.value())
            {
                return Err(Invalid(
                    "send automation lanes must have unique ascending return ids",
                ));
            }
            track
                .balance_lane
                .validate(crate::MixerLaneTarget::Balance)?;
            track.mute_lane.validate(crate::MixerLaneTarget::Mute)?;
            total_mixer_points = total_mixer_points
                .checked_add(track.balance_lane.points.len())
                .and_then(|n| n.checked_add(track.mute_lane.points.len()))
                .ok_or(Invalid("mixer automation point count overflow"))?;
            for (return_id, lane) in &track.send_lanes {
                if lane.points.is_empty() {
                    return Err(Invalid("empty send automation lane is not allowed"));
                }
                if !return_ids.contains(&return_id.value()) {
                    return Err(Invalid("send automation return target is missing"));
                }
                lane.validate(crate::MixerLaneTarget::Send(*return_id))?;
                total_mixer_points = total_mixer_points
                    .checked_add(lane.points.len())
                    .ok_or(Invalid("mixer automation point count overflow"))?;
            }
            if total_mixer_points > crate::MAX_MIXER_AUTOMATION_POINTS {
                return Err(Invalid("project mixer automation point limit reached"));
            }
        }

        // Session scenes and cells.
        let mut scene_indices = BTreeMap::new();
        for (index, scene) in self.session.scenes.iter().enumerate() {
            if scene
                .alternative_origin()
                .is_some_and(|id| id.value() == 0 || id.value() >= scene.id.value())
            {
                return Err(Invalid("invalid historical section identity"));
            }
            insert_id(scene.id.value(), &mut ids, &mut max_id)?;
            name_valid(&scene.name)?;
            scene.follow_action.validate()?;
            if let Some(timeline) = scene.timeline() {
                for (id, content) in timeline.lanes() {
                    if self.track(id).is_none() {
                        return Err(Invalid("scene track missing"));
                    }
                    self.validate_content(
                        content,
                        &mut ids,
                        &mut max_id,
                        &mut total_clips,
                        &mut total_notes,
                    )?;
                }
            }
            scene_indices.insert(scene.id.value(), index);
        }
        for section in self.arrangement_sections.iter() {
            if let Some(scene_id) = section.linked_scene
                && !scene_indices.contains_key(&scene_id.value())
            {
                return Err(Invalid("arrangement section references missing scene"));
            }
        }
        const WORDS: usize = crate::MAX_SCENES.div_ceil(64);
        let mut occupied = BTreeMap::new();
        if !self.session.cells.is_empty() {
            occupied.extend(
                self.tracks
                    .iter()
                    .map(|track| (track.id.value(), [0_u64; WORDS])),
            );
        }
        for cell in &self.session.cells {
            let row = occupied
                .get_mut(&cell.track.value())
                .ok_or(Invalid("session cell track is missing"))?;
            let &column = scene_indices
                .get(&cell.scene.value())
                .ok_or(Invalid("session cell scene is missing"))?;
            if self.session.scenes[column]
                .timeline()
                .is_some_and(|t| t.lane(cell.track).is_none())
            {
                return Err(Invalid("scene playback cell has no matching lane"));
            }
            let word = &mut row[column / 64];
            let mask = 1_u64 << (column % 64);
            if *word & mask != 0 {
                return Err(Invalid("session cell keys must be unique"));
            }
            *word |= mask;
            match &cell.content {
                crate::SessionCellContent::Stop => {}
                crate::SessionCellContent::Midi(clip) => {
                    if clip.playback_offset.raw() == u64::MAX {
                        return Err(Invalid("session midi playback window exhausted"));
                    }
                    insert_id(clip.id.value(), &mut ids, &mut max_id)?;
                    name_valid(clip.name())?;
                    total_clips = total_clips
                        .checked_add(1)
                        .ok_or(Invalid("clip count overflow"))?;
                    if total_clips > MAX_CLIPS {
                        return Err(Invalid("clip limit reached"));
                    }
                    let source = &clip.source;
                    let source_length = source.content.source_length;
                    crate::midi::validate_source_boundary(
                        source_length,
                        source.source_start,
                        source.loop_start,
                        source.loop_end,
                        source.looping,
                        source.one_shot_boundary,
                    )?;
                    if let Some(alias_content) = self.aliases.midi_content(clip.id)? {
                        if *alias_content != *source.content {
                            return Err(Invalid("alias midi member contradicts source"));
                        }
                    } else {
                        validate_inline_midi_content(
                            &source.content,
                            &mut ids,
                            &mut max_id,
                            &mut total_notes,
                        )?;
                    }
                    clip.volume.validate_source_length(source_length)?;
                }
                crate::SessionCellContent::Audio(clip) => {
                    let media = self
                        .assets
                        .get(&clip.asset)
                        .ok_or(Invalid("session audio media reference is missing"))?;
                    if clip.source_start >= clip.source_end
                        || clip.source_end > media.playback_frames()
                    {
                        return Err(Invalid("session audio source interval is outside media"));
                    }
                    insert_id(clip.id.value(), &mut ids, &mut max_id)?;
                    name_valid(clip.name())?;
                    total_clips = total_clips
                        .checked_add(1)
                        .ok_or(Invalid("clip count overflow"))?;
                    if total_clips > MAX_CLIPS {
                        return Err(Invalid("clip limit reached"));
                    }
                    if let Some(range) = clip.loop_range {
                        range.validate_source(clip.source_start, clip.source_end)?;
                    }
                }
            }
        }

        if self.next_id <= max_id {
            return Err(Invalid("next project id must exceed all existing ids"));
        }

        // Cross-cutting structural & reference validators.
        self.aliases.validate_bindings(self)?;
        self.validate_retained_audio_roots()?;
        self.validate_device_asset_references()?;
        self.validate_device_automation()?;
        self.validate_device_modulation()?;
        self.validate_serial_units()?;
        validate_out_section_boundaries(self)?;
        self.validate_source_bindings()?;
        self.validate_track_hierarchy()?;

        // Routing IDs, return feed uniqueness/gains, sidechains, and device output routes.
        let mut return_pairs = BTreeSet::new();
        let mut return_edges = Vec::with_capacity(self.routing.len());
        for feed in self.routing.iter() {
            let id = feed.id.value();
            if id == 0 || id >= self.next_id || !ids.insert(id) {
                return Err(Invalid(
                    "return feed id must be globally unique below allocator high-water",
                ));
            }
            if !feed.gain.is_finite() || !(0.0..=2.0).contains(&feed.gain) || feed.gain == 0.0 {
                return Err(Invalid(
                    "stored return feed gain must be positive and within 0..2",
                ));
            }
            if !return_ids.contains(&feed.source.value())
                || !return_ids.contains(&feed.destination.value())
            {
                return Err(Invalid("return feed owner no longer exists"));
            }
            if !return_pairs.insert((feed.source, feed.destination)) {
                return Err(Invalid("duplicate return feed"));
            }
            return_edges.push(RoutingEdge {
                source: RoutingOwner::Return(feed.source),
                target: RoutingOwner::Return(feed.destination),
                signal: RoutingSignal::Audio { channels: 2 },
            });
        }
        if !return_edges.is_empty() {
            self.validate_routing_proposal(&return_edges)?;
        }
        for feed in self.audio_feeds.iter() {
            let id = feed.id().value();
            if id == 0 || id >= self.next_id || !ids.insert(id) {
                return Err(Invalid(
                    "route id must be globally unique below allocator high-water",
                ));
            }
        }
        for route in self.midi_routes.iter() {
            let id = route.id().value();
            if id == 0 || id >= self.next_id || !ids.insert(id) {
                return Err(Invalid(
                    "route id must be globally unique below allocator high-water",
                ));
            }
        }
        if self
            .sidechains
            .windows(2)
            .any(|pair| pair[0].device >= pair[1].device)
        {
            return Err(Invalid("sidechains must have unique ascending device ids"));
        }
        if self
            .device_output_routes
            .windows(2)
            .any(|pair| (pair[0].device, pair[0].bus_index) >= (pair[1].device, pair[1].bus_index))
        {
            return Err(Invalid(
                "device output routes must have unique ascending (device, bus_index) keys",
            ));
        }
        for route in self.device_output_routes.iter() {
            if route.bus_index >= crate::MAX_DEVICE_OUTPUT_BUSES {
                return Err(Invalid("device output bus index exceeds capacity"));
            }
        }
        if !self.device_output_routes.is_empty() {
            self.validate_playback_routing()?;
        } else if !self.routing.is_empty()
            || !self.audio_feeds.is_empty()
            || !self.midi_routes.is_empty()
            || !self.sidechains.is_empty()
            || self.audio_modulation_inputs().next().is_some()
            || self.has_custom_track_io()
        {
            self.validate_playable_routes()?;
        }

        self.validate_arrangement_occupancy()?;
        self.validate_midi_volumes()?;
        Ok(())
    }
}

fn validate_inline_midi_content(
    content: &crate::MidiContent,
    ids: &mut BTreeSet<u64>,
    max_id: &mut u64,
    total_notes: &mut usize,
) -> Result<(), Invalid> {
    *total_notes = (*total_notes)
        .checked_add(content.notes.len())
        .ok_or(Invalid("note count overflow"))?;
    if *total_notes > crate::midi_note_capacity() {
        return Err(Invalid("note limit reached"));
    }
    for note in &content.notes {
        insert_id(note.id.value(), ids, max_id)?;
        crate::midi::validate_note(
            note.start,
            note.duration,
            content.source_length,
            note.pitch,
            note.channel,
            note.velocity,
        )?;
        note.expression.validate()?;
        crate::midi::validate_note_expression_points(&note.expression_points, note.duration)?;
    }
    crate::midi_note_overwrite::validate_occupancy(&content.notes)?;
    crate::midi::validate_expression_lanes(&content.expression_lanes, content.source_length)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::{Command, Created, Editor, Project, TrackId};

    #[test]
    fn validate_in_place_accepts_valid_project_and_rejects_broken_invariants() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "track".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::ReturnTrack(ret) = editor
            .execute(Command::from(crate::TrackCommand::AddReturnTrack {
                name: "reverb".into(),
            }))
            .unwrap()
        else {
            panic!("return");
        };
        editor
            .execute(Command::from(crate::TrackCommand::SetReturnSend {
                track,
                return_track: ret,
                gain: 0.5,
            }))
            .unwrap();
        editor.project().validate_in_place().unwrap();

        let mut bad_next_id = editor.project().clone();
        bad_next_id.next_id = 1;
        assert!(bad_next_id.validate_in_place().is_err());

        let mut bad_gain = editor.project().clone();
        bad_gain.master_gain = f32::NAN;
        assert!(bad_gain.validate_in_place().is_err());

        let mut bad_send = editor.project().clone();
        bad_send.tracks[0].sends[0].return_track = crate::ReturnId(9_999);
        assert!(bad_send.validate_in_place().is_err());

        let mut dup_track_id = editor.project().clone();
        let duplicate = dup_track_id.tracks[0].clone();
        dup_track_id.tracks.push(duplicate);
        assert!(dup_track_id.validate_in_place().is_err());

        let mut dangling_cell = editor.project().clone();
        dangling_cell.session.cells.push(crate::SessionCell {
            track: TrackId(7_777),
            scene: crate::SceneId(8_888),
            content: crate::SessionCellContent::Stop,
        });
        assert!(dangling_cell.validate_in_place().is_err());

        let mut bad_balance_lane = editor.project().clone();
        bad_balance_lane.tracks[0]
            .balance_lane
            .points
            .push(crate::MixerAutomationPoint {
                beat: crate::BeatTime::from_quarters(0).unwrap(),
                value: 2.5,
                outgoing: crate::AutomationInterpolation::Linear,
            });
        assert!(bad_balance_lane.validate_in_place().is_err());

        let mut bad_mute_lane = editor.project().clone();
        bad_mute_lane.tracks[0]
            .mute_lane
            .points
            .push(crate::MixerAutomationPoint {
                beat: crate::BeatTime::from_quarters(0).unwrap(),
                value: -0.5,
                outgoing: crate::AutomationInterpolation::Step,
            });
        assert!(bad_mute_lane.validate_in_place().is_err());

        let mut bad_send_lane = editor.project().clone();
        bad_send_lane.tracks[0].send_lanes.push((
            ret,
            crate::MixerAutomationLane {
                points: vec![crate::MixerAutomationPoint {
                    beat: crate::BeatTime::from_quarters(0).unwrap(),
                    value: f32::NAN,
                    outgoing: crate::AutomationInterpolation::Linear,
                }],
            },
        ));
        assert!(bad_send_lane.validate_in_place().is_err());

        let mut dup_tags = editor.project().clone();
        let tag = crate::TrackTag::new("drums").unwrap();
        dup_tags.tracks[0].tags = vec![tag.clone(), tag];
        assert!(dup_tags.validate_in_place().is_err());

        let Created::MarkType(mark_type) = editor
            .execute(Command::from(crate::TrackCommand::AddMarkType {
                name: "intro".into(),
                color: crate::ElementColor::Amber,
            }))
            .unwrap()
        else {
            panic!("mark type");
        };
        let mut adjacent_same_focal = editor.project().clone();
        adjacent_same_focal.tracks[0].focal_ranges = vec![
            crate::FocalRange::new(
                crate::BeatTime::from_quarters(0).unwrap(),
                crate::BeatTime::from_quarters(4).unwrap(),
                mark_type,
            )
            .unwrap(),
            crate::FocalRange::new(
                crate::BeatTime::from_quarters(4).unwrap(),
                crate::BeatTime::from_quarters(8).unwrap(),
                mark_type,
            )
            .unwrap(),
        ]
        .into();
        assert!(adjacent_same_focal.validate_in_place().is_err());
    }
}
