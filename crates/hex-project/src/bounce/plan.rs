//! Bounce target planning and adoption validation.
use super::*;
use std::collections::BTreeSet;

const EXTERNAL_ROUTING_UNSUPPORTED: &str = "bounce does not support external audio or midi routing";

pub(super) fn has_arrangement_clips(track: &crate::Track) -> bool {
    !track.clips().is_empty() || !track.midi_clips().is_empty()
}

pub(super) fn has_selected_ancestor(
    project: &Project,
    selected: &BTreeSet<TrackId>,
    mut parent: Option<TrackId>,
) -> bool {
    while let Some(group) = parent {
        if selected.contains(&group) {
            return true;
        }
        parent = project.track(group).and_then(crate::Track::parent_group);
    }
    false
}

impl Project {
    fn device_owner_track(&self, device: crate::DeviceId) -> Option<TrackId> {
        self.tracks.iter().find_map(|track| {
            track
                .devices()
                .iter()
                .chain(track.instrument().iter().copied())
                .any(|candidate| candidate.id() == device)
                .then_some(track.id())
        })
    }

    /// Reject tracks that receive external audio or MIDI routing, since bounce
    /// isolates the planned tracks without external feeds, MIDI routes,
    /// auxiliary device output buses, or other tracks' exclusive outputs.
    fn validate_bounce_incoming_routing(
        &self,
        includes: impl Fn(TrackId) -> bool,
    ) -> Result<(), Invalid> {
        let has_incoming = self
            .audio_feeds
            .iter()
            .any(|feed| includes(feed.destination()))
            || self
                .midi_routes
                .iter()
                .any(|route| includes(route.destination()))
            || self.tracks.iter().any(|track| {
                matches!(
                    track.output_destination(),
                    crate::TrackOutputDestination::Track(destination) if includes(destination)
                )
            })
            || self.device_output_routes.iter().any(|route| {
                matches!(
                    route.destination,
                    crate::DeviceOutputDestination::Track(destination) if includes(destination)
                ) && !self.device_owner_track(route.device).is_some_and(&includes)
            });
        if has_incoming {
            return Err(Invalid(EXTERNAL_ROUTING_UNSUPPORTED));
        }
        Ok(())
    }

    /// Contiguous source tree for one group submix. A shared native source
    /// crossing the boundary has no isolated group signal in the current graph.
    pub fn group_bounce_tracks(&self, group: TrackId) -> Result<&[crate::Track], Invalid> {
        let hierarchy = self.track_hierarchy()?;
        let range = hierarchy
            .row(group)
            .filter(|row| row.kind() == crate::TrackKind::Group)
            .ok_or(Invalid("bounce group no longer exists"))?
            .subtree_range();
        let members = self
            .tracks()
            .get(range.clone())
            .ok_or(Invalid("bounce group exceeds track inventory"))?;
        let sources: BTreeSet<_> = members.iter().filter_map(crate::Track::source_id).collect();
        if !sources.is_empty()
            && self.tracks()[..range.start]
                .iter()
                .chain(&self.tracks()[range.end..])
                .any(|track| {
                    track
                        .source_id()
                        .is_some_and(|source| sources.contains(&source))
                })
        {
            return Err(Invalid(
                "cannot bounce a group with a shared source crossing its boundary",
            ));
        }
        self.validate_bounce_incoming_routing(|id| members.iter().any(|track| track.id() == id))?;
        if members
            .get(1..)
            .unwrap_or_default()
            .iter()
            .any(|child| child.output_destination() != crate::TrackOutputDestination::Default)
        {
            return Err(Invalid(EXTERNAL_ROUTING_UNSUPPORTED));
        }
        Ok(members)
    }

    fn plan_whole_group_bounce(&self, group: TrackId) -> Result<BounceTrack, Invalid> {
        let members = self.group_bounce_tracks(group)?;
        let (_, children) = members
            .split_first()
            .ok_or(Invalid("bounce group is missing"))?;
        // Solo changes project-wide audibility. Refuse before render instead
        // of silently dropping non-soloed children or changing global solo.
        if children.iter().any(crate::Track::soloed) {
            return Err(Invalid(
                "unsolo the group children before bouncing in place",
            ));
        }
        for route in self.sidechains() {
            if children.iter().any(|track| track.id() == route.source)
                && !members.iter().any(|track| {
                    track
                        .devices()
                        .iter()
                        .any(|device| device.id() == route.device)
                })
            {
                return Err(Invalid(
                    "cannot collapse group children used as external sidechain keys",
                ));
            }
        }
        for route in self.device_output_routes() {
            let source_in_group = members.iter().any(|track| {
                track
                    .devices()
                    .iter()
                    .chain(track.instrument().iter().copied())
                    .any(|device| device.id() == route.device)
            });
            let dest_in_group = matches!(
                route.destination,
                crate::DeviceOutputDestination::Track(id)
                    if members.iter().any(|track| track.id() == id)
            );
            if source_in_group != dest_in_group {
                return Err(Invalid(
                    "cannot collapse a group with an external device output route",
                ));
            }
        }
        // Collapsing deletes children, which would drop any outgoing audio feed
        // or MIDI route sourced from a child. Outgoing routes from the group
        // row itself stay intact because the group row survives in place.
        let has_child_outgoing_route = self.audio_feeds.iter().any(|feed| {
            matches!(
                feed.source(),
                crate::RoutingOwner::Track(source)
                    if children.iter().any(|child| child.id() == source)
            )
        }) || self
            .midi_routes
            .iter()
            .any(|route| children.iter().any(|child| child.id() == route.source()));
        if has_child_outgoing_route {
            return Err(Invalid(EXTERNAL_ROUTING_UNSUPPORTED));
        }
        let mut clips = Vec::new();
        let mut start = u64::MAX;
        let mut end = 0;
        for track in children {
            if let Some(freeze) = track.frozen() {
                let last = freeze
                    .start
                    .checked_add(freeze.duration)
                    .ok_or(Invalid("frozen track render interval overflow"))?;
                start = start.min(freeze.start);
                end = end.max(last);
                continue;
            }
            for clip in track.clips().iter().filter(|clip| clip.active()) {
                let last = clip
                    .start()
                    .checked_add(clip.duration())
                    .ok_or(Invalid("bounce source interval overflows"))?;
                start = start.min(clip.start());
                end = end.max(last);
                clips.push(clip.id());
            }
            for clip in track.midi_clips().iter().filter(|clip| clip.active()) {
                let (first, last) = midi_frames(self, clip)?;
                start = start.min(first);
                end = end.max(last);
                clips.push(clip.id());
            }
        }
        if start == u64::MAX {
            return Err(Invalid(
                "group has no active arrangement material to bounce",
            ));
        }
        if end
            .checked_sub(start)
            .is_none_or(|n| n == 0 || n > MAX_ARRANGEMENT_BOUNCE_FRAMES)
        {
            return Err(Invalid("bounce exceeds its finite frame budget"));
        }
        Ok(BounceTrack {
            source: BounceSource::Arrangement,
            track: group,
            start,
            end,
            clips,
        })
    }

    fn validate_ordinary_whole_track(
        &self,
        id: TrackId,
        track: &crate::Track,
    ) -> Result<(), Invalid> {
        if track.kind() != crate::TrackKind::Ordinary {
            return Err(Invalid("whole-track bounce requires an ordinary track"));
        }
        self.validate_bounce_incoming_routing(|candidate| candidate == id)?;
        // In-place whole-track bounce replaces MIDI clips with audio and removes
        // devices/instruments, which would drop outgoing MIDI or auxiliary device
        // output bus routes.
        if self.midi_routes.iter().any(|route| route.source() == id)
            || self.device_output_routes.iter().any(|route| {
                track
                    .devices()
                    .iter()
                    .chain(track.instrument().iter().copied())
                    .any(|device| device.id() == route.device)
            })
        {
            return Err(Invalid(EXTERNAL_ROUTING_UNSUPPORTED));
        }
        // Removing a frozen receiver would re-enable the live peer input
        // that its frozen print currently replaces.
        if track.is_frozen()
            && track.receives_source_audio()
            && track.source_id().is_some_and(|source| {
                self.tracks()
                    .iter()
                    .any(|peer| peer.id() != id && peer.source_id() == Some(source))
            })
        {
            return Err(Invalid(
                "unfreeze the shared instrument receiver before bouncing it in place",
            ));
        }
        // Console cells are printed independently. A shared nonlinear source
        // cannot isolate those cells from another contributor's authored MIDI.
        let console = self
            .session_cells()
            .iter()
            .any(|cell| cell.track() == id && !matches!(cell.content(), SessionCellContent::Stop));
        if console
            && track.source_id().is_some_and(|source| {
                self.native_source(source)
                    .is_some_and(|definition| definition.receiver() == Some(id))
                    && self.tracks().iter().any(|peer| {
                        peer.id() != id
                            && peer.source_id() == Some(source)
                            && (!peer.midi_clips().is_empty()
                                || self.session_cells().iter().any(|cell| {
                                    cell.track() == peer.id()
                                        && matches!(cell.content(), SessionCellContent::Midi(_))
                                }))
                    })
            })
        {
            return Err(Invalid(
                "cannot independently bounce console cells while another shared-source contributor has midi",
            ));
        }
        Ok(())
    }

    fn plan_ordinary_whole_track(&self, track: &crate::Track) -> Result<Vec<BounceTrack>, Invalid> {
        let mut items = Vec::new();
        let mut clips = Vec::new();
        let mut start = u64::MAX;
        let mut end = 0;
        for clip in track.clips() {
            clips.push(clip.id());
            if !clip.active() {
                continue;
            }
            let last = clip
                .start()
                .checked_add(clip.duration())
                .ok_or(Invalid("bounce source interval overflows"))?;
            start = start.min(clip.start());
            end = end.max(last);
        }
        for clip in track.midi_clips() {
            clips.push(clip.id());
            if !clip.active() {
                continue;
            }
            let (first, last) =
                midi_frames(self, clip).map_err(|_| Invalid("bounce source interval overflows"))?;
            start = start.min(first);
            end = end.max(last);
        }
        if let Some(freeze) = track.frozen() {
            // The hidden clips are removed on adoption, but the audible
            // Arrangement extent comes entirely from the frozen source.
            start = freeze.start;
            end = start
                .checked_add(freeze.duration)
                .ok_or(Invalid("bounce source interval overflows"))?;
        }
        if start != u64::MAX {
            if end
                .checked_sub(start)
                .is_none_or(|n| n == 0 || n > MAX_ARRANGEMENT_BOUNCE_FRAMES)
            {
                return Err(Invalid("bounce exceeds its finite frame budget"));
            }
            items.push(BounceTrack {
                source: crate::BounceSource::Arrangement,
                track: track.id(),
                start,
                end,
                clips,
            });
        }
        items.extend(console::plan(self, track.id())?);
        Ok(items)
    }

    fn plan_whole_tracks_bounce(&self, ids: &[TrackId]) -> Result<Vec<BounceTrack>, Invalid> {
        if ids.is_empty() || ids.len() > crate::MAX_TRACKS {
            return Err(Invalid("select arrangement tracks to bounce"));
        }
        let selected: BTreeSet<_> = ids.iter().copied().collect();
        if selected.len() != ids.len() {
            return Err(Invalid("bounce contains duplicate tracks"));
        }
        for &id in ids {
            if self.track(id).is_none() {
                return Err(Invalid("bounce track no longer exists"));
            }
        }
        let multi = ids.len() > 1;
        let mut result = Vec::new();
        let mut cleared_only = false;
        for track in self.tracks() {
            let id = track.id();
            if !selected.contains(&id)
                || has_selected_ancestor(self, &selected, track.parent_group())
            {
                continue;
            }
            if track.is_group() {
                match self.plan_whole_group_bounce(id) {
                    Ok(item) => result.push(item),
                    Err(Invalid("group has no active arrangement material to bounce")) if multi => {
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            } else {
                self.validate_ordinary_whole_track(id, track)?;
                let items = self.plan_ordinary_whole_track(track)?;
                if items.is_empty() {
                    if has_arrangement_clips(track) {
                        cleared_only = true;
                    } else if !multi {
                        return Err(Invalid("select arrangement or console material to bounce"));
                    }
                }
                result.extend(items);
            }
        }
        if result.is_empty() && !cleared_only {
            return Err(Invalid("select arrangement or console material to bounce"));
        }
        Ok(result)
    }

    /// Reject unsupported adoption before a worker prepares or publishes files.
    pub fn validate_bounce_adoption(
        &self,
        target: &BounceTarget,
        in_place: bool,
        adoption: BounceAdoption,
    ) -> Result<(), Invalid> {
        match adoption {
            BounceAdoption::NewTracks => Ok(()),
            BounceAdoption::NewTracksMutingSources
                if !in_place
                    && matches!(
                        target,
                        BounceTarget::Clips(_)
                            | BounceTarget::Range(_)
                            | BounceTarget::MergedRange { .. }
                    ) =>
            {
                if let BounceTarget::Range(range) = target
                    && let Some(group) = group_range_owner(self, range)
                {
                    if range.tracks().len() != 1 {
                        return Err(Invalid("select one group row for bounce and mute"));
                    }
                    if self.sidechains().iter().any(|route| route.source == group) {
                        return Err(Invalid("cannot mute a group used as a sidechain key"));
                    }
                }
                self.validate_frozen_bounce_mutes(target)
            }
            BounceAdoption::NewTracksMutingSources => Err(Invalid(
                "bounce and mute requires selected clips or a time selection on new tracks",
            )),
            BounceAdoption::Drop(_) if !in_place && matches!(target, BounceTarget::Clips(_)) => {
                Ok(())
            }
            BounceAdoption::Drop(_) => {
                Err(Invalid("bounce drop requires dragged arrangement clips"))
            }
        }
    }

    fn validate_frozen_bounce_mutes(&self, target: &BounceTarget) -> Result<(), Invalid> {
        if !self.has_frozen_tracks() {
            return Ok(());
        }
        // Muting selected clips cannot silence the replacement freeze. A group
        // range mutes its bus directly and therefore keeps working for frozen children.
        let overlaps_freeze = |range: &TimeRange| {
            self.tracks().iter().any(|track| {
                track.frozen().is_some_and(|freeze| {
                    range.tracks().contains(&track.id())
                        && freeze.start < range.end()
                        && range.start() < freeze.start.saturating_add(freeze.duration)
                })
            })
        };
        let mutes_frozen = match target {
            BounceTarget::Clips(ids) => {
                let selected = crate::clip_selection_edit::selection_ids(ids)?;
                self.tracks()
                    .iter()
                    .filter(|track| track.is_frozen())
                    .any(|track| {
                        track
                            .clips()
                            .iter()
                            .map(|clip| clip.id())
                            .chain(track.midi_clips().iter().map(|clip| clip.id()))
                            .any(|id| selected.contains(&id))
                    })
            }
            BounceTarget::Range(range) => overlaps_freeze(range),
            BounceTarget::MergedRange {
                range,
                expand_groups,
            } => overlaps_freeze(&self.merged_bounce_tracks(range, *expand_groups)?),
            _ => false,
        };
        if mutes_frozen {
            return Err(Invalid(
                "unfreeze selected tracks before bouncing and muting their clips",
            ));
        }
        Ok(())
    }

    /// Validate a held-`b` clip drop before rendering: the same placement rules
    /// commit applies, so overlap and off-track drops refuse without a render.
    pub fn validate_bounce_drop(
        &self,
        target: &BounceTarget,
        drop: BounceDrop,
    ) -> Result<(), Invalid> {
        if !matches!(target, BounceTarget::Clips(_)) {
            return Err(Invalid("bounce drop requires dragged arrangement clips"));
        }
        let plan = self.plan_arrangement_bounce(target, false)?;
        commit::drop_placements(self, &plan, drop).map(|_| ())
    }
    /// Validate captured intent before rendering. No file or history mutation.
    pub fn plan_arrangement_bounce(
        &self,
        target: &BounceTarget,
        in_place: bool,
    ) -> Result<Vec<BounceTrack>, Invalid> {
        if let BounceTarget::AudioGroup { clips, range } = target {
            if !in_place {
                return Err(Invalid("audio grouping replaces its selected clips"));
            }
            return Ok(vec![crate::clip_consolidate::render::plan(
                self,
                clips,
                range.as_ref(),
            )?]);
        }
        if let BounceTarget::Consolidate { clips, range } = target {
            if !in_place {
                return Err(Invalid("consolidate replaces its selected clips in place"));
            }
            return crate::clip_consolidate::render::plan_consolidate(self, clips, range.as_ref());
        }
        if in_place && !target.is_whole_track() {
            return Err(Invalid(
                "bounce in place requires a complete track · use grouping for clips or time selections",
            ));
        }
        if let BounceTarget::MergedRange {
            range,
            expand_groups,
        } = target
        {
            return self
                .plan_merged_bounce(range, *expand_groups)
                .map(|item| vec![item]);
        }
        if let BounceTarget::Track(id) = target {
            if !in_place {
                return Err(Invalid("whole-track bounce requires in-place adoption"));
            }
            return self.plan_whole_tracks_bounce(&[*id]);
        }
        if let BounceTarget::Tracks(ids) = target {
            if !in_place {
                return Err(Invalid("whole-track bounce requires in-place adoption"));
            }
            return self.plan_whole_tracks_bounce(ids);
        }
        let selected = match target {
            BounceTarget::Clips(ids) => {
                if ids.is_empty() || ids.len() > crate::MAX_CLIPS {
                    return Err(Invalid("select arrangement clips to bounce"));
                }
                let set = ids.iter().copied().collect::<BTreeSet<_>>();
                if set.len() != ids.len() {
                    return Err(Invalid("bounce contains duplicate clips"));
                }
                set
            }
            BounceTarget::Range(range) => {
                range.validate_canonical_subset(self)?;
                BTreeSet::new()
            }
            BounceTarget::Track(_)
            | BounceTarget::Tracks(_)
            | BounceTarget::AudioGroup { .. }
            | BounceTarget::Consolidate { .. }
            | BounceTarget::MergedRange { .. } => {
                return Err(Invalid("special bounce plan was not resolved"));
            }
        };
        let mut found = 0;
        let mut result = Vec::new();
        for track in self.tracks() {
            let mut clips = Vec::new();
            let mut start = u64::MAX;
            let mut end = 0;
            if let BounceTarget::Range(range) = target {
                if !range.tracks().contains(&track.id()) {
                    continue;
                }
                if track.is_group() {
                    self.group_bounce_tracks(track.id())?;
                } else {
                    self.validate_bounce_incoming_routing(|candidate| candidate == track.id())?;
                }
                start = range.start();
                end = range.end();
            } else {
                let mut include = |id, first, last| {
                    start = start.min(first);
                    end = end.max(last);
                    clips.push(id);
                };
                for clip in track
                    .clips()
                    .iter()
                    .filter(|clip| selected.contains(&clip.id()))
                {
                    let last = clip
                        .start()
                        .checked_add(clip.duration())
                        .ok_or(Invalid("bounce source interval overflows"))?;
                    include(clip.id(), clip.start(), last);
                }
                for clip in track
                    .midi_clips()
                    .iter()
                    .filter(|clip| selected.contains(&clip.id()))
                {
                    let (first, last) = midi_frames(self, clip)
                        .map_err(|_| Invalid("bounce source interval overflows"))?;
                    include(clip.id(), first, last);
                }
                if clips.is_empty() {
                    continue;
                }
                self.validate_bounce_incoming_routing(|candidate| candidate == track.id())?;
                found += clips.len();
            }
            if end
                .checked_sub(start)
                .is_none_or(|n| n == 0 || n > MAX_ARRANGEMENT_BOUNCE_FRAMES)
            {
                return Err(Invalid("bounce exceeds its finite frame budget"));
            }
            result.push(BounceTrack {
                source: crate::BounceSource::Arrangement,
                track: track.id(),
                start,
                end,
                clips,
            });
        }
        if matches!(target, BounceTarget::Clips(_)) && found != selected.len() {
            return Err(Invalid("bounce clip no longer exists in arrangement"));
        }
        if result.is_empty() {
            return Err(Invalid("select arrangement or console material to bounce"));
        }
        if !in_place
            && self
                .tracks()
                .len()
                .checked_add(result.len())
                .is_none_or(|n| n > crate::MAX_TRACKS)
        {
            return Err(Invalid("bounce exceeds track limit"));
        }
        Ok(result)
    }

    /// Expand selected group rows to their complete subtrees in canonical
    /// order. Non-contiguous selections keep only the selected rows and the
    /// subtrees of selected groups without pulling in intermediate tracks.
    pub fn merged_bounce_range(&self, range: &TimeRange) -> Result<TimeRange, Invalid> {
        let indices = range.validate_canonical_subset(self)?;
        let hierarchy = self.track_hierarchy()?;
        let mut included = [false; crate::MAX_TRACKS];
        for index in indices {
            let row = hierarchy
                .rows()
                .get(index)
                .ok_or(Invalid("bounce track changed"))?;
            if row.kind() == crate::TrackKind::Group {
                let flags = included
                    .get_mut(row.subtree_range())
                    .ok_or(Invalid("bounce group exceeds track inventory"))?;
                flags.fill(true);
            } else {
                let flag = included
                    .get_mut(index)
                    .ok_or(Invalid("bounce track exceeds track inventory"))?;
                *flag = true;
            }
        }
        let tracks = self
            .tracks()
            .iter()
            .enumerate()
            .filter_map(|(index, track)| {
                included
                    .get(index)
                    .copied()
                    .unwrap_or(false)
                    .then_some(track.id())
            })
            .collect();
        TimeRange::new(tracks, range.start(), range.end())
    }

    /// Resolve the canonical track set for a merged bounce, optionally
    /// expanding selected group rows to their complete subtrees.
    pub fn merged_bounce_tracks(
        &self,
        range: &TimeRange,
        expand_groups: bool,
    ) -> Result<TimeRange, Invalid> {
        if expand_groups {
            self.merged_bounce_range(range)
        } else {
            range.validate_canonical_subset(self)?;
            Ok(range.clone())
        }
    }

    /// Strict parent-group chain from outermost root group to direct parent.
    fn strict_parent_groups(&self, track: TrackId) -> Vec<TrackId> {
        let mut chain = Vec::new();
        let mut cursor = self.track(track).and_then(crate::Track::parent_group);
        while let Some(parent) = cursor {
            chain.push(parent);
            cursor = self.track(parent).and_then(crate::Track::parent_group);
        }
        chain.reverse();
        chain
    }

    /// Resolve the insertion anchor for a merged bounce: keep the merged track
    /// inside the deepest strict enclosing group shared by all selected tracks
    /// (so selections strictly inside a group land inside that group right below
    /// the last selected track, while selections including a group row or
    /// crossing outside it land in the enclosing parent / top level without
    /// double-routing through a printed group bus).
    fn merged_bounce_anchor(&self, tracks: &[TrackId]) -> Result<TrackId, Invalid> {
        let (&first, rest) = tracks
            .split_first()
            .ok_or(Invalid("select arrangement tracks to bounce"))?;
        let mut common = self.strict_parent_groups(first);
        for &id in rest {
            if common.is_empty() {
                break;
            }
            let ancestors = self.strict_parent_groups(id);
            let shared = common
                .iter()
                .zip(ancestors.iter())
                .take_while(|(a, b)| a == b)
                .count();
            common.truncate(shared);
        }
        let common_parent = common.last().copied();
        let mut anchor = *tracks
            .last()
            .ok_or(Invalid("select arrangement tracks to bounce"))?;
        while let Some(track) = self.track(anchor) {
            if track.parent_group() == common_parent {
                break;
            }
            let Some(parent) = track.parent_group() else {
                break;
            };
            anchor = parent;
        }
        Ok(anchor)
    }

    fn plan_merged_bounce(
        &self,
        range: &TimeRange,
        expand_groups: bool,
    ) -> Result<BounceTrack, Invalid> {
        if range.duration() > MAX_ARRANGEMENT_BOUNCE_FRAMES {
            return Err(Invalid("bounce exceeds its finite frame budget"));
        }
        if self.tracks().len() >= crate::MAX_TRACKS {
            return Err(Invalid("bounce exceeds track limit"));
        }
        let expanded = self.merged_bounce_tracks(range, expand_groups)?;
        let tracks = expanded.tracks();
        self.validate_bounce_incoming_routing(|id| tracks.contains(&id))?;
        for &id in tracks {
            let track = self.track(id).ok_or(Invalid("bounce track changed"))?;
            if !matches!(
                track.output_destination(),
                crate::TrackOutputDestination::Default | crate::TrackOutputDestination::Main
            ) {
                return Err(Invalid(EXTERNAL_ROUTING_UNSUPPORTED));
            }
            if !track.midi_clips().is_empty()
                && let Some(receiver) = track
                    .source_id()
                    .and_then(|source| self.native_source(source))
                    .and_then(crate::NativeSource::receiver)
                && !tracks.contains(&receiver)
            {
                return Err(Invalid(
                    "include the shared instrument receiver in the bounce selection",
                ));
            }
        }
        for route in self.sidechains() {
            if !tracks.contains(&route.source)
                && matches!(self.sidechain_destination(route.device)?, crate::RoutingOwner::Track(track) if tracks.contains(&track))
            {
                return Err(Invalid(
                    "include the sidechain key track in the bounce selection",
                ));
            }
        }
        let track = self.merged_bounce_anchor(tracks)?;
        Ok(BounceTrack {
            source: BounceSource::Arrangement,
            track,
            start: range.start(),
            end: range.end(),
            clips: Vec::new(),
        })
    }
}
