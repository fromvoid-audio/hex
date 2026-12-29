//! Track creation, naming, mixer, transport and project-level edit helpers and dispatch.
use super::{Command, Created, TrackCommand, TrackDeviceSlot};
use crate::{
    Invalid, LoopRegion, MAX_NAME_BYTES, MAX_TRACKS, MeterPoint, Project, TempoPoint, Track,
    TrackContent, TrackId,
};

pub(crate) fn name_valid(name: &str) -> Result<(), Invalid> {
    if name.trim().is_empty() || name.len() > MAX_NAME_BYTES || name.chars().any(char::is_control) {
        Err(Invalid(
            "name must be nonempty, without control characters, and at most 1024 bytes",
        ))
    } else {
        Ok(())
    }
}

pub(crate) fn insert_track_before(
    project: &mut Project,
    name: String,
    before_track: Option<TrackId>,
) -> Result<TrackId, Invalid> {
    name_valid(&name)?;
    if project.tracks.len() >= MAX_TRACKS {
        return Err(Invalid("track limit reached"));
    }
    let index = match before_track {
        Some(track) => project
            .tracks
            .iter()
            .position(|candidate| candidate.id == track)
            .ok_or(Invalid("track insertion anchor no longer exists"))?,
        None => project.tracks.len(),
    };
    let parent_group = project.tracks.get(index).and_then(Track::parent_group);
    let track = new_track(project, name, crate::TrackKind::Ordinary, parent_group)?;
    let id = track.id();
    project.tracks.insert(index, track);
    Ok(id)
}

pub(crate) fn insert_track_before_with_gain(
    project: &mut Project,
    name: String,
    before_track: Option<TrackId>,
    gain: Option<f32>,
) -> Result<TrackId, Invalid> {
    if gain.is_some_and(|value| !value.is_finite() || !(0.0..=2.0).contains(&value)) {
        return Err(Invalid("gain must be finite and within 0..2"));
    }
    let track = insert_track_before(project, name, before_track)?;
    if let Some(gain) = gain {
        project.track_mut(track)?.gain = gain;
    }
    Ok(track)
}

pub(crate) fn new_track(
    project: &mut Project,
    name: String,
    kind: crate::TrackKind,
    parent_group: Option<TrackId>,
) -> Result<Track, Invalid> {
    name_valid(&name)?;
    if project.tracks.len() >= MAX_TRACKS {
        return Err(Invalid("track limit reached"));
    }
    if parent_group.is_some_and(|id| !project.track(id).is_some_and(Track::is_group)) {
        return Err(Invalid("track parent must be an existing group"));
    }
    let name = project.allocate_track_name(name, None);
    let id = TrackId(project.allocate_id()?);
    let color = crate::appearance::new_track_color(project);
    Ok(Track::from_data(crate::TrackData {
        group_output_mutes: Default::default(),
        focal_ranges: Default::default(),
        tags: Vec::new(),
        kind,
        parent_group,
        group_track_limit: None,
        color,
        gain_lane: crate::GainLane::default(),
        balance_lane: crate::MixerAutomationLane::default(),
        mute_lane: crate::MixerAutomationLane::default(),
        group_device_automation: Vec::new(),
        send_lanes: Vec::new(),
        frozen: None,
        output_destination: crate::TrackOutputDestination::Default,
        input_monitoring: crate::InputMonitoring::Auto,
        id,
        name,
        automatic_name: false,
        gain: 1.0,
        balance: 0.0,
        muted: false,
        soloed: false,
        solo_locked: false,
        processing_bypassed: false,
        automation_mode: crate::AutomationMode::Read,
        devices: Vec::new(),
        out_device_count: 0,
        midi_processors: Vec::new(),
        instrument: None,
        retained_source_path: false,
        instrument_position: None,
        content: TrackContent::default().into(),
        sends: Vec::new(),
    }))
}

impl Project {
    /// Unmuting a member or enabling solo clears ancestor mutes in the same
    /// edit. Solo still belongs to the member so siblings stay out of the
    /// audition. An unmuted group can itself have a muted parent.
    fn unmute_parent_groups(&mut self, members: &[TrackId]) -> Result<(), Invalid> {
        for &id in members {
            let mut parent = self.track(id).and_then(Track::parent_group);
            for _ in 0..crate::MAX_GROUP_DEPTH {
                let Some(group) = parent else { break };
                let track = self.track_mut(group)?;
                if track.muted() {
                    track.muted = false;
                }
                parent = track.parent_group();
            }
        }
        Ok(())
    }

    pub(super) fn apply_track_command(
        &mut self,
        command: TrackCommand,
    ) -> Result<Created, Invalid> {
        match command {
            TrackCommand::WithAutoGroupColor(inner) => self.apply_with_auto_group_color(*inner),
            TrackCommand::RetrospectiveCapture {
                commands,
                session_notes,
            } => self.apply_retrospective_capture(commands, session_notes),
            return_cmd @ (TrackCommand::AddReturnTrack { .. }
            | TrackCommand::AddReturnTrackWithGain { .. }
            | TrackCommand::RemoveReturnTrack(_)
            | TrackCommand::RenameReturnTrack { .. }
            | TrackCommand::ReturnGain { .. }
            | TrackCommand::SetReturnPreFader { .. }
            | TrackCommand::ToggleReturnMute(_)
            | TrackCommand::ReturnMute { .. }
            | TrackCommand::SetReturnSend { .. }) => crate::returns::apply_track(self, return_cmd),
            TrackCommand::EditGroove(edit) => {
                self.edit_groove(edit)?;
                Ok(Created::None)
            }
            TrackCommand::SetTuning(tuning) => {
                self.tuning = tuning;
                Ok(Created::None)
            }
            TrackCommand::FreezeTrack {
                track,
                path,
                start,
                duration,
                frames,
            } => self.freeze_track(track, path, start, duration, frames),
            TrackCommand::FreezeTrackWithAsset {
                track,
                asset,
                start,
                duration,
            } => self.freeze_track_with_asset(track, asset, start, duration),
            TrackCommand::UnfreezeTrack { track } => self.unfreeze_track(track),
            TrackCommand::SetTrackColor { track, color } => {
                self.track_mut(track)?.color = color;
                Ok(Created::None)
            }
            TrackCommand::ApplyGroupColorToTracks(group) => self.apply_group_color_to_tracks(group),
            TrackCommand::ToggleTrackFocalRange {
                tracks,
                start,
                end,
                mark_type,
            } => {
                self.toggle_track_focal_range(&tracks, start, end, mark_type)?;
                Ok(Created::None)
            }
            TrackCommand::RemoveTrackFocalRange { track, start, end } => {
                self.remove_track_focal_range(track, start, end)?;
                Ok(Created::None)
            }
            TrackCommand::ClearTrackMarks { track, mark_type } => {
                self.clear_track_marks(track, mark_type)?;
                Ok(Created::None)
            }
            TrackCommand::SeedDefaultMarkTypes => {
                self.seed_default_mark_types()?;
                Ok(Created::None)
            }
            TrackCommand::AddMarkType { name, color } => {
                Ok(Created::MarkType(self.add_mark_type(name, color)?))
            }
            TrackCommand::UpdateMarkType {
                mark_type,
                name,
                color,
            } => {
                self.update_mark_type(mark_type, name, color)?;
                Ok(Created::None)
            }
            TrackCommand::RemoveMarkType(mark_type) => {
                self.remove_mark_type(mark_type)?;
                Ok(Created::None)
            }
            TrackCommand::GainBy { track, amount } => {
                if !amount.is_finite() {
                    return Err(Invalid("gain adjustment must be finite"));
                }
                let gain = (self
                    .track(track)
                    .ok_or(Invalid("track no longer exists"))?
                    .gain
                    + amount)
                    .clamp(0.0, 2.0);
                self.apply(Command::from(TrackCommand::Gain { track, gain }))
            }
            TrackCommand::BalanceBy { track, amount } => {
                if !amount.is_finite() {
                    return Err(Invalid("balance adjustment must be finite"));
                }
                let balance = (self
                    .track(track)
                    .ok_or(Invalid("track no longer exists"))?
                    .balance
                    + amount)
                    .clamp(-1.0, 1.0);
                self.apply(Command::from(TrackCommand::Balance { track, balance }))
            }
            TrackCommand::MasterGainBy { amount } => {
                if !amount.is_finite() {
                    return Err(Invalid("master gain adjustment must be finite"));
                }
                let gain = (self.master_gain + amount).clamp(0.0, 2.0);
                self.apply(Command::from(TrackCommand::MasterGain { gain }))
            }
            TrackCommand::ToggleTracksMute(tracks) => {
                let mut muted = false;
                for id in tracks.ids() {
                    muted |= !self
                        .track(*id)
                        .ok_or(Invalid("track selection no longer exists"))?
                        .muted;
                }
                for track in &mut self.tracks {
                    if tracks.ids().contains(&track.id()) {
                        track.muted = muted;
                    }
                }
                if !muted {
                    self.unmute_parent_groups(tracks.ids())?;
                }
                Ok(Created::None)
            }
            TrackCommand::ToggleMute(track) => {
                let muted = !self
                    .track(track)
                    .ok_or(Invalid("track no longer exists"))?
                    .muted;
                self.apply(Command::from(TrackCommand::Mute { track, muted }))
            }
            TrackCommand::SetReferenceTrackWithAsset(import) => {
                self.set_reference_track_with_asset(*import)
            }
            TrackCommand::SetReferenceTrack { asset, name } => {
                self.set_reference_track(asset, name)
            }
            TrackCommand::ClearReferenceTrack => self.clear_reference_track(),
            TrackCommand::SetReferenceGain { gain_millidb } => {
                self.set_reference_gain(gain_millidb)
            }
            TrackCommand::CaptureReferenceSlot { index, slot } => {
                self.set_reference_slot(index, Some(slot))?;
                self.set_reference_active_slot(Some(index))
            }
            TrackCommand::SetReferenceSlot { index, slot } => self.set_reference_slot(index, slot),
            TrackCommand::SetReferenceActiveSlot { slot } => self.set_reference_active_slot(slot),
            TrackCommand::TransferDrumPad {
                track,
                receive_note,
                copy,
            } => self.transfer_drum_pad(track, receive_note, copy),
            TrackCommand::SetDrumPadPlayNote { track, play_note } => {
                if play_note > 127 {
                    return Err(Invalid("drum pad notes must be within 0..127"));
                }
                let crate::TrackKind::DrumPad {
                    play_note: note, ..
                } = &mut self.track_mut(track)?.kind
                else {
                    return Err(Invalid("select a drum pad channel"));
                };
                *note = play_note;
                Ok(Created::None)
            }
            TrackCommand::InsertDrumPad {
                rack,
                receive_note,
                play_note,
                name,
                state,
            } => self.insert_drum_pad(rack, receive_note, play_note, name, state),
            TrackCommand::InsertTrackWithDevice {
                name,
                before_track,
                slot,
                state,
            } => {
                let track = insert_track_before(self, name, before_track)?;
                match slot {
                    TrackDeviceSlot::Instrument => {
                        self.apply(Command::from(crate::DeviceCommand::InsertInstrument {
                            track,
                            state,
                        }))?;
                    }
                    TrackDeviceSlot::Effect => {
                        self.apply(Command::from(crate::DeviceCommand::InsertDevice {
                            track,
                            before: None,
                            state,
                        }))?;
                    }
                }
                Ok(Created::Track(track))
            }
            TrackCommand::InsertDefaultTrack { before_track } => {
                let destination = self.track_destination_before(before_track)?;
                Ok(Created::Track(crate::track_name::insert_default_track(
                    self,
                    destination,
                )?))
            }
            TrackCommand::InsertDefaultTrackWithGain { destination, gain } => {
                if !gain.is_finite() || !(0.0..=2.0).contains(&gain) {
                    return Err(Invalid("gain must be finite and within 0..2"));
                }
                let track = crate::track_name::insert_default_track(self, destination)?;
                self.track_mut(track)?.gain = gain;
                Ok(Created::Track(track))
            }
            TrackCommand::InsertDefaultTrackWithDevice {
                before_track,
                slot,
                state,
                device_name,
            } => crate::track_name::insert_default_track_with_device(
                self,
                before_track,
                slot,
                state,
                device_name,
            ),
            TrackCommand::InsertDefaultTrackWithDeviceAndGain {
                before_track,
                slot,
                state,
                device_name,
                gain,
            } => {
                if !gain.is_finite() || !(0.0..=2.0).contains(&gain) {
                    return Err(Invalid("gain must be finite and within 0..2"));
                }
                let Created::Track(track) = crate::track_name::insert_default_track_with_device(
                    self,
                    before_track,
                    slot,
                    state,
                    device_name,
                )?
                else {
                    return Err(Invalid("device track creation returned no track"));
                };
                self.track_mut(track)?.gain = gain;
                Ok(Created::Track(track))
            }
            TrackCommand::AddTakeLane { target } => {
                let row = self
                    .track(target)
                    .ok_or(Invalid("comp track no longer exists"))?;
                if row.is_group() || row.is_frozen() {
                    return Err(Invalid("choose an unfrozen comp track"));
                }
                let destination = crate::TrackOutputDestination::Track(target);
                let number = self
                    .tracks()
                    .iter()
                    .filter(|t| t.output_destination() == destination)
                    .count()
                    + 1;
                let name = format!("{} · take {}", row.name(), number);
                let name = if name_valid(&name).is_ok() {
                    name
                } else {
                    format!("take {number}")
                };
                let id = insert_track_before(self, name, Some(target))?;
                self.track_mut(id)?.muted = true;
                self.set_track_output(id, destination)?;
                Ok(Created::Track(id))
            }
            TrackCommand::AddTrack { name } => {
                Ok(Created::Track(insert_track_before(self, name, None)?))
            }
            TrackCommand::InsertTrack { name, before_track } => Ok(Created::Track(
                insert_track_before(self, name, before_track)?,
            )),
            TrackCommand::MoveTrackBefore { track, before } => {
                self.move_track_before(track, before)
            }
            TrackCommand::MoveTracksBefore { tracks, before } => {
                self.move_tracks_before(&tracks, before)
            }
            TrackCommand::GroupTracks { tracks, name } => self.group_tracks(&tracks, name),
            TrackCommand::UngroupTrack(group) => self.ungroup_track(group),
            TrackCommand::ReparentTracks {
                tracks,
                destination,
            } => self.reparent_tracks(&tracks, destination),
            TrackCommand::DuplicateTracks {
                tracks,
                without_clips,
            } => {
                let destination = self.track_destination_after_selection(&tracks)?;
                let clipboard = self.capture_tracks(&tracks, without_clips)?;
                crate::track_clipboard::paste(self, &clipboard, destination)
            }
            TrackCommand::RemoveTracks(ids) => self.remove_track_subtrees(&ids),
            TrackCommand::RemoveTrack(id) => self.remove_track_subtrees(&[id]),
            TrackCommand::AssignTrackTag { track, tag, color } => {
                let new_color = !self.tag_colors.contains_key(&tag);
                if new_color && self.tag_colors.len() >= crate::MAX_PROJECT_TAG_COLORS {
                    return Err(Invalid("project tag palette is full"));
                }
                self.track_mut(track)?.tags = vec![tag.clone()];
                if new_color {
                    std::sync::Arc::make_mut(&mut self.tag_colors).insert(tag, color);
                }
                Ok(Created::None)
            }
            TrackCommand::SetTrackTags { track, tags } => {
                let tags = crate::track_tags::canonical_list(tags)?;
                self.track_mut(track)?.tags = tags;
                Ok(Created::None)
            }
            TrackCommand::SetGroupTrackLimit { track, limit } => {
                if let Some(limit) = limit
                    && !(1..=crate::MAX_GROUP_TRACK_LIMIT).contains(&limit)
                {
                    return Err(Invalid("group track limit must be between 1 and 999"));
                }
                let target = self.track_mut(track)?;
                if !target.is_group() {
                    return Err(Invalid("group track limit requires a group track"));
                }
                target.group_track_limit = limit;
                Ok(Created::None)
            }
            TrackCommand::RenameTrack { track, name } => {
                name_valid(&name)?;
                let name = self.allocate_track_name(name, Some(crate::RoutingOwner::Track(track)));
                let target = self.track_mut(track)?;
                target.name = name;
                target.automatic_name = false;
                Ok(Created::None)
            }
            TrackCommand::Gain { track, gain } => {
                crate::track_gain_group::apply(self, &mut [(track, gain)])
            }
            TrackCommand::SetTrackGains { mut gains } => {
                crate::track_gain_group::apply(self, &mut gains)
            }
            TrackCommand::Balance { track, balance } => {
                if !balance.is_finite() || !(-1.0..=1.0).contains(&balance) {
                    return Err(Invalid("balance must be finite and within -1..1"));
                }
                self.track_mut(track)?.balance = balance;
                Ok(Created::None)
            }
            TrackCommand::MasterGain { gain } => {
                if !gain.is_finite() || !(0.0..=2.0).contains(&gain) {
                    return Err(Invalid("master gain must be finite and within 0..2"));
                }
                self.master_gain = gain;
                Ok(Created::None)
            }
            TrackCommand::SetTargetGain { target_db } => {
                self.target_gain_db = target_db.map(crate::validate_target_gain_db).transpose()?;
                Ok(Created::None)
            }
            TrackCommand::SetProjectTempo { tempo } => {
                self.set_project_tempo(tempo)?;
                Ok(Created::None)
            }
            TrackCommand::SetTempoPoint { beat, tempo } => {
                self.set_tempo_point(TempoPoint::new(beat, tempo))?;
                Ok(Created::None)
            }
            TrackCommand::SetMeterPoint { beat, meter } => {
                self.meter_map = std::sync::Arc::new(
                    self.meter_map.replace_point(MeterPoint::new(beat, meter))?,
                );
                Ok(Created::None)
            }
            TrackCommand::Mute { track, muted } => {
                let target = self.track_mut(track)?;
                let unmuting = target.muted && !muted;
                target.muted = muted;
                if unmuting {
                    self.unmute_parent_groups(&[track])?;
                }
                Ok(Created::None)
            }
            TrackCommand::ToggleSolo { track, exclusive } => {
                let currently_soloed = self
                    .track(track)
                    .ok_or(Invalid("track no longer exists"))?
                    .soloed;
                if currently_soloed {
                    self.track_mut(track)?.soloed = false;
                } else {
                    if exclusive {
                        for item in &mut self.tracks {
                            item.soloed = false;
                        }
                    }
                    self.track_mut(track)?.soloed = true;
                    self.unmute_parent_groups(&[track])?;
                }
                Ok(Created::None)
            }
            TrackCommand::ToggleSoloTracks { tracks, exclusive } => {
                let ids = tracks.ids();
                if ids.iter().any(|id| self.track(*id).is_none()) {
                    return Err(Invalid("solo selection no longer exists"));
                }
                let enable = !self
                    .tracks
                    .iter()
                    .filter(|track| ids.contains(&track.id()))
                    .all(|track| track.soloed);
                for track in &mut self.tracks {
                    if ids.contains(&track.id()) {
                        track.soloed = enable;
                    } else if enable && exclusive {
                        track.soloed = false;
                    }
                }
                if enable {
                    self.unmute_parent_groups(ids)?;
                }
                Ok(Created::None)
            }
            TrackCommand::IsolateSoloTracks { tracks } => {
                let ids = tracks.ids();
                if ids.iter().any(|id| self.track(*id).is_none()) {
                    return Err(Invalid("solo selection no longer exists"));
                }
                let already_isolated = self
                    .tracks
                    .iter()
                    .all(|track| track.soloed == ids.contains(&track.id()));
                for track in &mut self.tracks {
                    track.soloed = !already_isolated && ids.contains(&track.id());
                }
                if !already_isolated {
                    self.unmute_parent_groups(ids)?;
                }
                Ok(Created::None)
            }
            TrackCommand::ClearAllSolos => {
                for track in &mut self.tracks {
                    track.soloed = false;
                }
                Ok(Created::None)
            }
            TrackCommand::ToggleSoloLock { track } => {
                let locked = self
                    .track(track)
                    .ok_or(Invalid("track no longer exists"))?
                    .solo_locked;
                let target = self.track_mut(track)?;
                target.solo_locked = !locked;
                if target.solo_locked {
                    target.soloed = false;
                    self.unmute_parent_groups(&[track])?;
                }
                Ok(Created::None)
            }
            TrackCommand::ToggleSoloLockTracks { tracks } => {
                let ids = tracks.ids();
                if ids.iter().any(|id| self.track(*id).is_none()) {
                    return Err(Invalid("solo lock selection no longer exists"));
                }
                let enable = !self
                    .tracks
                    .iter()
                    .filter(|track| ids.contains(&track.id()))
                    .all(|track| track.solo_locked);
                for track in &mut self.tracks {
                    if ids.contains(&track.id()) {
                        track.solo_locked = enable;
                        if enable {
                            track.soloed = false;
                        }
                    }
                }
                if enable {
                    self.unmute_parent_groups(ids)?;
                }
                Ok(Created::None)
            }
            TrackCommand::ToggleProcessingBypass { track } => {
                let target = self.track_mut(track)?;
                target.processing_bypassed = !target.processing_bypassed;
                Ok(Created::None)
            }
            TrackCommand::ToggleMainProcessingBypass => {
                self.main_processing_bypassed = !self.main_processing_bypassed;
                Ok(Created::None)
            }
            TrackCommand::ToggleMainMono => {
                self.main_mono = !self.main_mono;
                Ok(Created::None)
            }
            TrackCommand::SetLoopRegion {
                start,
                end,
                enabled,
            } => {
                self.loop_region = Some(LoopRegion::new(start, end, enabled)?);
                Ok(Created::None)
            }
            TrackCommand::ToggleLoopRegion => {
                let region = self.loop_region.ok_or(Invalid("no loop region is set"))?;
                self.loop_region = Some(LoopRegion::new(
                    region.start(),
                    region.end(),
                    !region.enabled(),
                )?);
                Ok(Created::None)
            }
            TrackCommand::ClearLoopRegion => {
                self.loop_region = None;
                Ok(Created::None)
            }
            TrackCommand::PasteTracks {
                clipboard,
                destination,
            } => crate::track_clipboard::paste(self, &clipboard, destination),
        }
    }

    fn apply_with_auto_group_color(&mut self, command: Command) -> Result<Created, Invalid> {
        let command = command.into_without_auto_group_color();
        let mut before_parents = Vec::new();
        before_parents
            .try_reserve_exact(self.tracks.len())
            .map_err(|_| Invalid("could not reserve track group membership snapshot"))?;
        for track in &self.tracks {
            before_parents.push((track.id(), track.parent_group()));
        }
        let created = self.apply(command)?;
        // Preorder guarantees every parent group appears before its children, so
        // updating in order propagates any newly assigned color deterministically.
        for index in 0..self.tracks.len() {
            let Some(group_id) = self.tracks[index].parent_group() else {
                continue;
            };
            let track_id = self.tracks[index].id();
            let already_in_group = before_parents
                .iter()
                .any(|(id, parent)| *id == track_id && *parent == Some(group_id));
            if !already_in_group && let Some(group_color) = self.track(group_id).map(Track::color) {
                self.tracks[index].color = group_color;
            }
        }
        Ok(created)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_valid_rejects_empty_whitespace_and_control_characters() {
        assert!(name_valid("lead").is_ok());
        assert!(name_valid("   ").is_err());
        assert!(name_valid("bad\nname").is_err());
    }

    #[test]
    fn insert_track_before_rejects_unknown_anchor_without_mutating_project() {
        let mut project = Project::new(48_000).expect("project");
        let before = project.clone();
        assert!(insert_track_before(&mut project, "audio".into(), Some(TrackId(999))).is_err());
        assert_eq!(project, before);
    }

    #[test]
    fn auto_group_color_applies_to_group_entry_creation_and_grouping_with_single_step_undo() {
        use crate::{Editor, ElementColor, TrackDestination, TrackSelectionIds};

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(t1) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "t1".into() }))
            .unwrap()
        else {
            panic!("t1");
        };
        let Created::Track(t2) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "t2".into() }))
            .unwrap()
        else {
            panic!("t2");
        };
        let Created::Track(t3) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "t3".into() }))
            .unwrap()
        else {
            panic!("t3");
        };
        editor
            .execute(Command::from(TrackCommand::SetTrackColor {
                track: t1,
                color: ElementColor::Cyan,
            }))
            .unwrap();
        editor
            .execute(Command::from(TrackCommand::SetTrackColor {
                track: t2,
                color: ElementColor::Rose,
            }))
            .unwrap();
        editor
            .execute(Command::from(TrackCommand::SetTrackColor {
                track: t3,
                color: ElementColor::Amber,
            }))
            .unwrap();

        // Grouping t1 and t2 with auto-group-color gives the new group and both children Cyan.
        let Created::Track(group) = editor
            .execute(
                Command::from(TrackCommand::GroupTracks {
                    tracks: TrackSelectionIds::new(&[t1, t2]).unwrap(),
                    name: "drums".into(),
                })
                .with_auto_group_color(true),
            )
            .unwrap()
        else {
            panic!("group");
        };
        assert_eq!(
            editor.project().track(group).unwrap().color(),
            ElementColor::Cyan
        );
        assert_eq!(
            editor.project().track(t1).unwrap().color(),
            ElementColor::Cyan
        );
        assert_eq!(
            editor.project().track(t2).unwrap().color(),
            ElementColor::Cyan
        );

        // Manually recoloring t2 inside the group is preserved when reordering inside the same group.
        editor
            .execute(Command::from(TrackCommand::SetTrackColor {
                track: t2,
                color: ElementColor::Violet,
            }))
            .unwrap();
        editor
            .execute(
                Command::from(TrackCommand::ReparentTracks {
                    tracks: TrackSelectionIds::new(&[t2]).unwrap(),
                    destination: TrackDestination {
                        parent_group: Some(group),
                        before: Some(t1),
                    },
                })
                .with_auto_group_color(true),
            )
            .unwrap();
        assert_eq!(
            editor.project().track(t2).unwrap().color(),
            ElementColor::Violet
        );

        // Reparenting t3 (Amber) into the Cyan group adopts Cyan in one undoable step.
        editor
            .execute(
                Command::from(TrackCommand::ReparentTracks {
                    tracks: TrackSelectionIds::new(&[t3]).unwrap(),
                    destination: TrackDestination {
                        parent_group: Some(group),
                        before: None,
                    },
                })
                .with_auto_group_color(true),
            )
            .unwrap();
        assert_eq!(
            editor.project().track(t3).unwrap().parent_group(),
            Some(group)
        );
        assert_eq!(
            editor.project().track(t3).unwrap().color(),
            ElementColor::Cyan
        );

        // Single undo restores both parent_group (None) and original color (Amber).
        assert!(editor.undo());
        assert_eq!(editor.project().track(t3).unwrap().parent_group(), None);
        assert_eq!(
            editor.project().track(t3).unwrap().color(),
            ElementColor::Amber
        );
        assert!(editor.redo());
        assert_eq!(
            editor.project().track(t3).unwrap().parent_group(),
            Some(group)
        );
        assert_eq!(
            editor.project().track(t3).unwrap().color(),
            ElementColor::Cyan
        );

        // Inserting a new track inside the group inherits Cyan.
        let Created::Track(t4) = editor
            .execute(
                Command::from(TrackCommand::InsertDefaultTrackWithGain {
                    destination: crate::TrackDestination {
                        parent_group: Some(group),
                        before: Some(t1),
                    },
                    gain: 0.5,
                })
                .with_auto_group_color(true),
            )
            .unwrap()
        else {
            panic!("t4");
        };
        assert_eq!(
            editor.project().track(t4).unwrap().parent_group(),
            Some(group)
        );
        assert_eq!(
            editor.project().track(t4).unwrap().color(),
            ElementColor::Cyan
        );

        // Exiting the group keeps the track's color unchanged.
        editor
            .execute(
                Command::from(TrackCommand::ReparentTracks {
                    tracks: TrackSelectionIds::new(&[t2]).unwrap(),
                    destination: TrackDestination {
                        parent_group: None,
                        before: None,
                    },
                })
                .with_auto_group_color(true),
            )
            .unwrap();
        assert_eq!(editor.project().track(t2).unwrap().parent_group(), None);
        assert_eq!(
            editor.project().track(t2).unwrap().color(),
            ElementColor::Violet
        );
    }

    #[test]
    fn group_track_limit_validates_bounds_undoes_and_does_not_block_adding_tracks() {
        use crate::{
            Editor, GroupTrackLimitSnapshot, MAX_GROUP_TRACK_LIMIT, TrackDestination,
            TrackSelectionIds,
        };

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(t1) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "t1".into() }))
            .unwrap()
        else {
            panic!("t1");
        };
        let Created::Track(t2) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "t2".into() }))
            .unwrap()
        else {
            panic!("t2");
        };
        let Created::Track(t3) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "t3".into() }))
            .unwrap()
        else {
            panic!("t3");
        };
        let Created::Track(group) = editor
            .execute(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[t1, t2]).unwrap(),
                name: "drums".into(),
            }))
            .unwrap()
        else {
            panic!("group");
        };

        assert_eq!(
            editor.project().track(group).unwrap().group_track_limit(),
            None
        );
        assert!(!editor.project().has_group_track_limits());

        // Reject invalid bounds, non-group tracks, and missing tracks without mutating state.
        let before = editor.project().clone();
        for invalid in [
            TrackCommand::SetGroupTrackLimit {
                track: group,
                limit: Some(0),
            },
            TrackCommand::SetGroupTrackLimit {
                track: group,
                limit: Some(MAX_GROUP_TRACK_LIMIT + 1),
            },
            TrackCommand::SetGroupTrackLimit {
                track: t1,
                limit: Some(2),
            },
            TrackCommand::SetGroupTrackLimit {
                track: TrackId(999),
                limit: Some(2),
            },
        ] {
            assert!(editor.execute(Command::from(invalid)).is_err());
        }
        assert_eq!(editor.project(), &before);

        // Set limit to 2, then update to MAX_GROUP_TRACK_LIMIT, then clear.
        editor
            .execute(Command::from(TrackCommand::SetGroupTrackLimit {
                track: group,
                limit: Some(2),
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(group).unwrap().group_track_limit(),
            Some(2)
        );
        assert!(editor.project().has_group_track_limits());

        // Visual-only contract: reparenting a 3rd track into the group still succeeds.
        editor
            .execute(Command::from(TrackCommand::ReparentTracks {
                tracks: TrackSelectionIds::new(&[t3]).unwrap(),
                destination: TrackDestination {
                    parent_group: Some(group),
                    before: None,
                },
            }))
            .unwrap();
        assert_eq!(
            editor
                .project()
                .tracks()
                .iter()
                .filter(|t| t.parent_group() == Some(group))
                .count(),
            3
        );
        assert_eq!(
            editor.project().track(group).unwrap().group_track_limit(),
            Some(2)
        );

        // Snapshot round-trip and malformed snapshot rejection.
        let snapshot = editor.project().snapshot();
        assert_eq!(
            snapshot.group_track_limits,
            vec![GroupTrackLimitSnapshot {
                track: group.value(),
                limit: 2,
            }]
        );
        assert_eq!(
            &Project::from_snapshot(snapshot.clone()).unwrap(),
            editor.project()
        );
        let mut zero_limit = snapshot.clone();
        zero_limit.group_track_limits[0].limit = 0;
        assert!(Project::from_snapshot(zero_limit).is_err());
        let mut over_max = snapshot.clone();
        over_max.group_track_limits[0].limit = MAX_GROUP_TRACK_LIMIT + 1;
        assert!(Project::from_snapshot(over_max).is_err());
        let mut non_group = snapshot.clone();
        non_group.group_track_limits[0].track = t1.value();
        assert!(Project::from_snapshot(non_group).is_err());
        let mut duplicate = snapshot.clone();
        duplicate.group_track_limits.push(GroupTrackLimitSnapshot {
            track: group.value(),
            limit: 4,
        });
        assert!(Project::from_snapshot(duplicate).is_err());

        // Duplicating a group preserves its configured track limit.
        let Created::Tracks {
            first: dup_group, ..
        } = editor
            .execute(Command::from(TrackCommand::DuplicateTracks {
                tracks: TrackSelectionIds::new(&[group]).unwrap(),
                without_clips: false,
            }))
            .unwrap()
        else {
            panic!("duplicated");
        };
        assert_eq!(
            editor
                .project()
                .track(dup_group)
                .unwrap()
                .group_track_limit(),
            Some(2)
        );

        // Setting max bound and clearing round-trip through Undo/Redo cleanly.
        editor
            .execute(Command::from(TrackCommand::SetGroupTrackLimit {
                track: group,
                limit: Some(MAX_GROUP_TRACK_LIMIT),
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(group).unwrap().group_track_limit(),
            Some(MAX_GROUP_TRACK_LIMIT)
        );
        editor
            .execute(Command::from(TrackCommand::SetGroupTrackLimit {
                track: group,
                limit: None,
            }))
            .unwrap();
        assert_eq!(
            editor.project().track(group).unwrap().group_track_limit(),
            None
        );
        assert!(editor.undo());
        assert_eq!(
            editor.project().track(group).unwrap().group_track_limit(),
            Some(MAX_GROUP_TRACK_LIMIT)
        );
        assert!(editor.undo());
        assert_eq!(
            editor.project().track(group).unwrap().group_track_limit(),
            Some(2)
        );
        assert!(editor.redo());
        assert_eq!(
            editor.project().track(group).unwrap().group_track_limit(),
            Some(MAX_GROUP_TRACK_LIMIT)
        );
        assert!(editor.redo());
        assert_eq!(
            editor.project().track(group).unwrap().group_track_limit(),
            None
        );
    }

    #[test]
    fn member_switches_open_only_their_ancestor_groups_in_one_history_step() {
        use crate::{Editor, TrackSelectionIds};
        let mut project = Project::new(48_000).unwrap();
        let [kick, snare, pad] = ["kick", "snare", "pad"]
            .map(|name| insert_track_before(&mut project, name.into(), None).unwrap());
        let selection = |ids: &[TrackId]| TrackSelectionIds::new(ids).unwrap();
        let mut group = |ids: &[TrackId], name: &str| {
            let Created::Track(id) = project.group_tracks(&selection(ids), name.into()).unwrap()
            else {
                panic!("expected group")
            };
            id
        };
        let drums = group(&[kick, snare], "drums");
        let outer = group(&[drums, pad], "all");
        let mut editor = Editor::new(project, 16).unwrap();
        editor
            .execute(
                TrackCommand::ToggleTracksMute(selection(&[outer, drums, kick, snare, pad])).into(),
            )
            .unwrap();
        let muted = editor.project().clone();
        let tracks = selection(&[kick, pad]);
        for command in [
            TrackCommand::ToggleMute(kick),
            TrackCommand::ToggleTracksMute(tracks.clone()),
            TrackCommand::ToggleSolo {
                track: kick,
                exclusive: false,
            },
            TrackCommand::ToggleSoloTracks {
                tracks: tracks.clone(),
                exclusive: true,
            },
            TrackCommand::IsolateSoloTracks {
                tracks: tracks.clone(),
            },
            TrackCommand::ToggleSoloLock { track: kick },
            TrackCommand::ToggleSoloLockTracks { tracks },
        ] {
            let solo = !matches!(
                command,
                TrackCommand::ToggleMute(_) | TrackCommand::ToggleTracksMute(_)
            );
            editor.execute(command.clone().into()).unwrap();
            let track = |id| editor.project().track(id).unwrap();
            for parent in [outer, drums] {
                assert!(!track(parent).muted(), "{command:?}");
                assert!(!track(parent).soloed() && !track(parent).solo_locked());
            }
            assert!(track(snare).muted() && !track(snare).soloed() && !track(snare).solo_locked());
            assert_eq!(track(kick).muted(), solo);
            assert_eq!(track(kick).soloed() || track(kick).solo_locked(), solo);
            assert!(editor.undo());
            assert_eq!(editor.project(), &muted);

            // Re-muting a group during an audition is an explicit choice.
            // Switching the member off must leave that choice intact.
            assert!(editor.redo());
            editor
                .execute(TrackCommand::ToggleMute(outer).into())
                .unwrap();
            editor.execute(command.into()).unwrap();
            assert!(editor.project().track(outer).unwrap().muted());
            assert!(editor.undo() && editor.undo() && editor.undo());
        }
    }

    #[test]
    fn toggle_solo_lock_persists_across_regular_solo_and_snapshot_roundtrip() {
        let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(sub) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "sub".into() }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Track(kick) = editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: "kick".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Track(pad) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "pad".into() }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Track(foundation) = editor
            .execute(Command::from(TrackCommand::GroupTracks {
                tracks: crate::TrackSelectionIds::new(&[sub, kick]).unwrap(),
                name: "foundation".into(),
            }))
            .unwrap()
        else {
            panic!("group");
        };
        assert!(!editor.project().has_solo_locked_tracks());

        // Regular solo on foundation, then switching to locked solo clears regular solo on it.
        editor
            .execute(Command::from(TrackCommand::ToggleSolo {
                track: foundation,
                exclusive: true,
            }))
            .unwrap();
        assert!(editor.project().track(foundation).unwrap().soloed());
        editor
            .execute(Command::from(TrackCommand::ToggleSoloLock {
                track: foundation,
            }))
            .unwrap();
        assert!(editor.project().has_solo_locked_tracks());
        assert!(editor.project().track(foundation).unwrap().solo_locked());
        assert!(!editor.project().track(foundation).unwrap().soloed());

        // Regular soloing sub, switching to kick, and clearing all regular solos retain lock.
        editor
            .execute(Command::from(TrackCommand::IsolateSoloTracks {
                tracks: crate::TrackSelectionIds::new(&[sub]).unwrap(),
            }))
            .unwrap();
        assert!(editor.project().track(sub).unwrap().soloed());
        assert!(editor.project().track(foundation).unwrap().solo_locked());

        editor
            .execute(Command::from(TrackCommand::IsolateSoloTracks {
                tracks: crate::TrackSelectionIds::new(&[kick]).unwrap(),
            }))
            .unwrap();
        assert!(!editor.project().track(sub).unwrap().soloed());
        assert!(editor.project().track(kick).unwrap().soloed());
        assert!(editor.project().track(foundation).unwrap().solo_locked());

        editor
            .execute(Command::from(TrackCommand::ClearAllSolos))
            .unwrap();
        assert!(!editor.project().track(kick).unwrap().soloed());
        assert!(editor.project().track(foundation).unwrap().solo_locked());

        // Snapshot round-trip preserves solo_locked_tracks and rejects malformed lists.
        let snapshot = editor.project().snapshot();
        assert_eq!(snapshot.solo_locked_tracks, vec![foundation.value()]);
        let restored = Project::from_snapshot(snapshot.clone()).unwrap();
        assert!(restored.track(foundation).unwrap().solo_locked());
        assert!(!restored.track(pad).unwrap().solo_locked());

        let mut duplicate = snapshot.clone();
        duplicate.solo_locked_tracks.push(foundation.value());
        assert!(Project::from_snapshot(duplicate).is_err());

        let mut missing = snapshot;
        missing.solo_locked_tracks = vec![999_999];
        assert!(Project::from_snapshot(missing).is_err());

        // Multi-track ToggleSoloLockTracks enables mixed selections and disables when all locked.
        let selection = crate::TrackSelectionIds::new(&[foundation, pad]).unwrap();
        editor
            .execute(Command::from(TrackCommand::ToggleSoloLockTracks {
                tracks: selection.clone(),
            }))
            .unwrap();
        assert!(editor.project().track(foundation).unwrap().solo_locked());
        assert!(editor.project().track(pad).unwrap().solo_locked());

        editor
            .execute(Command::from(TrackCommand::ToggleSoloLockTracks {
                tracks: selection,
            }))
            .unwrap();
        assert!(!editor.project().has_solo_locked_tracks());

        // Undo/Redo restores locked solo state cleanly.
        assert!(editor.undo());
        assert!(editor.project().track(foundation).unwrap().solo_locked());
        assert!(editor.project().track(pad).unwrap().solo_locked());
        assert!(editor.redo());
        assert!(!editor.project().has_solo_locked_tracks());
    }

    #[test]
    fn toggle_processing_bypass_and_main_bypass_roundtrip_and_undo() {
        let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(lead) = editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: "lead".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Track(pad) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "pad".into() }))
            .unwrap()
        else {
            panic!("track");
        };
        assert!(!editor.project().has_processing_bypass());
        assert!(!editor.project().track(lead).unwrap().processing_bypassed());
        assert!(!editor.project().main_processing_bypassed());

        editor
            .execute(Command::from(TrackCommand::ToggleProcessingBypass {
                track: lead,
            }))
            .unwrap();
        assert!(editor.project().has_processing_bypass());
        assert!(editor.project().track(lead).unwrap().processing_bypassed());
        assert!(!editor.project().track(pad).unwrap().processing_bypassed());

        editor
            .execute(Command::from(TrackCommand::ToggleMainProcessingBypass))
            .unwrap();
        assert!(editor.project().main_processing_bypassed());

        let snapshot = editor.project().snapshot();
        assert_eq!(snapshot.processing_bypassed_tracks, vec![lead.value()]);
        assert!(snapshot.main_processing_bypassed);
        let restored = Project::from_snapshot(snapshot.clone()).unwrap();
        assert!(restored.track(lead).unwrap().processing_bypassed());
        assert!(!restored.track(pad).unwrap().processing_bypassed());
        assert!(restored.main_processing_bypassed());

        let mut duplicate = snapshot.clone();
        duplicate.processing_bypassed_tracks.push(lead.value());
        assert!(Project::from_snapshot(duplicate).is_err());

        let mut missing = snapshot;
        missing.processing_bypassed_tracks = vec![999_999];
        assert!(Project::from_snapshot(missing).is_err());

        // Undo/Redo restores both Main and track processing bypass states.
        assert!(editor.undo());
        assert!(!editor.project().main_processing_bypassed());
        assert!(editor.project().track(lead).unwrap().processing_bypassed());
        assert!(editor.undo());
        assert!(!editor.project().has_processing_bypass());
        assert!(editor.redo());
        assert!(editor.project().track(lead).unwrap().processing_bypassed());
        assert!(editor.redo());
        assert!(editor.project().main_processing_bypassed());
    }

    #[test]
    fn toggle_main_mono_roundtrip_and_undo() {
        let mut editor = crate::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        assert!(!editor.project().main_mono());

        editor
            .execute(Command::from(TrackCommand::ToggleMainMono))
            .unwrap();
        assert!(editor.project().main_mono());

        let snapshot = editor.project().snapshot();
        assert!(snapshot.main_mono);
        let restored = Project::from_snapshot(snapshot).unwrap();
        assert!(restored.main_mono());

        assert!(editor.undo());
        assert!(!editor.project().main_mono());
        assert!(editor.redo());
        assert!(editor.project().main_mono());
    }

    #[test]
    fn auto_group_color_applies_to_clip_moves_time_ranges_and_audio_imports_into_group() {
        use crate::{
            AudioImportWarp, BeatTime, ClipCommand, Editor, ElementColor, ExistingAudioPlacement,
            MidiCommand, TimeRange, TrackSelectionIds,
        };
        use std::path::PathBuf;

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let Created::Track(g1) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "g1".into() }))
            .unwrap()
        else {
            panic!("g1");
        };
        let Created::Track(g2) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "g2".into() }))
            .unwrap()
        else {
            panic!("g2");
        };
        let Created::Track(outside) = editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: "outside".into(),
            }))
            .unwrap()
        else {
            panic!("outside");
        };
        let Created::Track(group) = editor
            .execute(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[g1, g2]).unwrap(),
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("group");
        };
        editor
            .execute(Command::from(TrackCommand::SetTrackColor {
                track: group,
                color: ElementColor::Cyan,
            }))
            .unwrap();

        let Created::Clip(midi_clip) = editor
            .execute(Command::from(MidiCommand::PlaceMidiClip {
                track: outside,
                start: BeatTime::from_quarters(4).unwrap(),
                length: BeatTime::ONE,
            }))
            .unwrap()
        else {
            panic!("midi");
        };
        let Created::Asset(asset) = editor
            .execute(Command::from(ClipCommand::AddAsset {
                path: PathBuf::from("/tmp/source.wav"),
                sample_rate: 48_000,
                frames: 48_000,
            }))
            .unwrap()
        else {
            panic!("asset");
        };
        let Created::Clip(audio_clip) = editor
            .execute(Command::from(ClipCommand::PlaceClip {
                track: outside,
                asset,
                start: 0,
                duration: 24_000,
                source_offset: 0,
                source_length: 24_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("audio clip");
        };

        // MoveClipToNewTrack inside group with auto-color inherits Cyan and undoes in one step.
        let before_move = editor.project().tracks().len();
        editor
            .execute(
                Command::from(ClipCommand::MoveClipToNewTrack {
                    clip: audio_clip,
                    name: "moved".into(),
                    before_track: Some(g2),
                    start: 0,
                    initial_gain: Some(0.5),
                })
                .with_auto_group_color(true),
            )
            .unwrap();
        let moved_track = editor
            .project()
            .tracks()
            .iter()
            .find(|t| t.name() == "moved")
            .unwrap();
        assert_eq!(moved_track.parent_group(), Some(group));
        assert_eq!(moved_track.color(), ElementColor::Cyan);
        assert!(editor.undo());
        assert_eq!(editor.project().tracks().len(), before_move);

        // MoveMidiClipToNewTrack inside group with auto-color inherits Cyan.
        editor
            .execute(
                Command::from(MidiCommand::MoveMidiClipToNewTrack {
                    clip: midi_clip,
                    name: "moved midi".into(),
                    before_track: Some(g2),
                    start: BeatTime::ZERO,
                    initial_gain: Some(0.5),
                })
                .with_auto_group_color(true),
            )
            .unwrap();
        let midi_track = editor
            .project()
            .tracks()
            .iter()
            .find(|t| t.name() == "moved midi")
            .unwrap();
        assert_eq!(midi_track.parent_group(), Some(group));
        assert_eq!(midi_track.color(), ElementColor::Cyan);
        assert!(editor.undo());

        // MoveTimeRangeToNewTracks wrapped in WithAutoGroupColor + WithLockedAutomation inherits Cyan.
        let range = TimeRange::new(vec![outside], 0, 24_000).unwrap();
        editor
            .execute(
                Command::from(ClipCommand::MoveTimeRangeToNewTracks {
                    range,
                    before_track: Some(g2),
                    frame: 0,
                    initial_gain: Some(0.5),
                })
                .with_auto_group_color(true)
                .with_locked_automation(true),
            )
            .unwrap();
        let range_track = editor
            .project()
            .tracks()
            .iter()
            .find(|t| t.parent_group() == Some(group) && t.id() != g1 && t.id() != g2)
            .unwrap();
        assert_eq!(range_track.color(), ElementColor::Cyan);
        assert!(editor.undo());

        // Grouped arrangement audio imports (prepared + existing) respect WithAutoGroupColor.
        let (created, _) = editor
            .execute_grouped_audio_imports_prepared(
                vec![
                    Command::from(ClipCommand::ImportPreparedAudioTrackAt {
                        name: "imp fresh".into(),
                        before_track: Some(g2),
                        start: 0,
                        path: PathBuf::from("/tmp/imp.wav"),
                        source_sample_rate: 48_000,
                        source_frames: 24_000,
                        playback_frames: 24_000,
                        conversion_version: 0,
                    })
                    .with_auto_group_color(true),
                    Command::from(ClipCommand::ImportExistingAudio {
                        asset,
                        placement: ExistingAudioPlacement::NewTrack {
                            name: "imp reuse".into(),
                            before_track: Some(g2),
                            start: 0,
                        },
                    })
                    .with_auto_group_color(true),
                ],
                AudioImportWarp::Off,
                Some(0.25),
                None,
                0,
                |_, _| Ok::<(), Invalid>(()),
            )
            .unwrap();
        assert_eq!(created.len(), 2);
        for item in created {
            let Created::Imported { track, .. } = item else {
                panic!("expected imported track");
            };
            let inserted = editor.project().track(track).unwrap();
            assert_eq!(inserted.parent_group(), Some(group));
            assert_eq!(inserted.color(), ElementColor::Cyan);
            assert_eq!(inserted.gain(), 0.25);
        }
        assert!(editor.undo());
        assert_eq!(editor.project().tracks().len(), before_move);

        // Changing the group color to Rose and importing again adopts Rose (proving inheritance,
        // not accidental coincidence with Cyan).
        editor
            .execute(Command::from(TrackCommand::SetTrackColor {
                track: group,
                color: ElementColor::Rose,
            }))
            .unwrap();
        let (created_rose, _) = editor
            .execute_grouped_audio_imports_prepared(
                vec![
                    Command::from(ClipCommand::ImportExistingAudio {
                        asset,
                        placement: ExistingAudioPlacement::NewTrack {
                            name: "imp rose".into(),
                            before_track: Some(g2),
                            start: 0,
                        },
                    })
                    .with_auto_group_color(true),
                ],
                AudioImportWarp::Off,
                None,
                None,
                0,
                |_, _| Ok::<(), Invalid>(()),
            )
            .unwrap();
        let Created::Imported {
            track: rose_track, ..
        } = created_rose[0]
        else {
            panic!("expected imported track");
        };
        assert_eq!(
            editor.project().track(rose_track).unwrap().color(),
            ElementColor::Rose
        );
    }
}
