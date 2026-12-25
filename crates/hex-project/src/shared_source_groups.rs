//! Moves instruments that several tracks share onto group tracks.
//!
//! Projects saved before groups could hold an instrument linked several tracks
//! to one retained source, whose audio came out of one receiving track. Opening
//! such a project turns that receiver into the group: it keeps its identity,
//! devices, mixer and routing, so the audio path does not change. Its notes move
//! to a new track inside, next to the other linked tracks.
use crate::{
    DeviceOutputDestination, InputMonitoring, Invalid, Project, SessionCellContent, SourceId,
    Track, TrackId, TrackKind, TrackOutputDestination,
};
use std::sync::Arc;

/// What [`Project::with_shared_sources_on_groups`] changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SharedSourceConversion {
    /// Groups that now hold a formerly shared instrument.
    pub groups: Vec<TrackId>,
    /// Names of the tracks that still share an instrument, one entry per instrument.
    pub unconverted: Vec<Vec<String>>,
}

impl Project {
    /// Convert every instrument shared by several tracks into a group instrument.
    /// A source that cannot be converted without changing the sound stays shared
    /// and is reported. Without shared sources the project is returned unchanged.
    pub fn with_shared_sources_on_groups(mut self) -> (Self, SharedSourceConversion) {
        let mut report = SharedSourceConversion::default();
        let sources: Vec<_> = self
            .native_sources()
            .iter()
            .map(crate::NativeSource::id)
            .collect();
        for source in sources {
            let linked: Vec<_> = self
                .tracks()
                .iter()
                .filter(|track| track.source_id() == Some(source))
                .collect();
            if linked.len() < 2 || linked.iter().any(|track| track.is_group()) {
                continue;
            }
            let names = linked.iter().map(|track| track.name().to_owned()).collect();
            match self.clone().shared_source_on_group(source) {
                Ok((converted, group)) => {
                    self = converted;
                    report.groups.push(group);
                }
                Err(_) => report.unconverted.push(names),
            }
        }
        (self, report)
    }

    fn shared_source_on_group(mut self, source: SourceId) -> Result<(Self, TrackId), Invalid> {
        let receiver = self
            .native_source(source)
            .ok_or(Invalid("native source no longer exists"))?
            .receiver();
        let players: Vec<_> = self
            .tracks()
            .iter()
            .filter(|track| track.source_id() == Some(source) && Some(track.id()) != receiver)
            .map(Track::id)
            .collect();
        let group = match receiver {
            Some(receiver) => receiver,
            None => self.insert_silent_group(source, &players)?,
        };
        self.detach_players(group, &players)?;
        let index = self.track_index(group)?;
        let mut inside = Vec::with_capacity(players.len() + 1);
        if receiver.is_some() {
            inside.extend(self.split_receiver(index)?);
        }
        let mut kept = Vec::with_capacity(self.tracks.len() + 1);
        let mut moved = Vec::with_capacity(players.len());
        for mut track in std::mem::take(&mut *self.tracks) {
            if players.contains(&track.id()) {
                track.parent_group = Some(group);
                track.instrument_position = Some(0);
                moved.push(track);
            } else {
                kept.push(track);
            }
        }
        inside.extend(moved);
        let first = kept
            .iter()
            .position(|track| track.id() == group)
            .and_then(|index| index.checked_add(1))
            .ok_or(Invalid("group track is missing"))?;
        kept.splice(first..first, inside);
        self.tracks = kept.into();
        self.sync_group_instruments()?;
        // Restoring checks every project invariant, including limits and routing.
        Ok((Self::from_snapshot(self.snapshot())?, group))
    }

    /// Nothing received this source, so it was silent. A muted group keeps it so.
    fn insert_silent_group(
        &mut self,
        source: SourceId,
        players: &[TrackId],
    ) -> Result<TrackId, Invalid> {
        let first = players.first().ok_or(Invalid("source has no tracks"))?;
        let index = self.track_index(*first)?;
        let (parent, color) = {
            let track = &self.tracks[index];
            (track.parent_group, track.color)
        };
        let definition = self
            .native_source(source)
            .ok_or(Invalid("native source no longer exists"))?;
        let name = definition.name().to_owned();
        let binding = definition.binding()?;
        let mut group = crate::edit::new_track(self, name, TrackKind::Group, parent)?;
        let id = group.id();
        group.color = color;
        group.muted = true;
        group.instrument = Some(binding);
        group.instrument_position = Some(0);
        self.tracks.insert(index, group);
        self.set_native_source_receiver(source, Some(id))?;
        self.track_mut(id)?.retained_source_path = true;
        Ok(id)
    }

    /// Keep the players' own audio off the group's effects and fader, and keep
    /// notes that sound because of a soloed group the player now leaves.
    fn detach_players(&mut self, group: TrackId, players: &[TrackId]) -> Result<(), Invalid> {
        let kept_groups = self.enclosing_groups(group);
        for &player in players {
            let soloed = self.enclosing_groups(player).iter().any(|id| {
                !kept_groups.contains(id) && self.track(*id).is_some_and(|track| track.soloed)
            });
            let output = self
                .track(player)
                .filter(|track| track.output_destination() == TrackOutputDestination::Default)
                .filter(|track| self.carries_audio(track))
                .map(|track| match track.parent_group {
                    Some(parent) => TrackOutputDestination::Track(parent),
                    None => TrackOutputDestination::Main,
                });
            let track = self.track_mut(player)?;
            track.soloed |= soloed;
            if let Some(output) = output {
                track.output_destination = output;
            }
        }
        Ok(())
    }

    /// Turn the receiver into a group. Returns the track that takes over its
    /// notes and input, or `None` if it only passed on the instrument's audio.
    fn split_receiver(&mut self, index: usize) -> Result<Option<Track>, Invalid> {
        let receiver = &self.tracks[index];
        if receiver.is_frozen() {
            return Err(Invalid("a frozen track cannot become a group"));
        }
        let id = receiver.id();
        let content_moves = self.has_content(receiver)
            || !receiver.midi_processors().is_empty()
            || !receiver.focal_ranges.is_empty()
            || receiver.input_monitoring != InputMonitoring::Auto
            || receiver.soloed
            || receiver.solo_locked
            || self
                .audio_feeds()
                .iter()
                .any(|feed| feed.destination() == id)
            || self
                .midi_routes()
                .iter()
                .any(|route| route.source() == id || route.destination() == id);
        let inside = if content_moves || !receiver.retained_source_path {
            let source = receiver.clone();
            let mut track =
                crate::edit::new_track(self, source.name().to_owned(), TrackKind::Ordinary, None)?;
            track.parent_group = Some(id);
            track.color = source.color;
            track.tags = source.tags.clone();
            track.focal_ranges = source.focal_ranges.clone();
            track.content = source.content.clone();
            track.midi_processors = source.midi_processors.clone();
            track.input_monitoring = source.input_monitoring;
            track.soloed = source.soloed;
            track.solo_locked = source.solo_locked;
            track.processing_bypassed = source.processing_bypassed;
            track.automation_mode = source.automation_mode;
            track.group_device_automation = source.group_device_automation.clone();
            track.instrument = source.instrument.clone();
            track.instrument_position = Some(0);
            self.move_track_references(id, track.id());
            Some(track)
        } else {
            None
        };
        let group = &mut self.tracks[index];
        group.kind = TrackKind::Group;
        group.retained_source_path = true;
        group.content = Default::default();
        group.midi_processors.clear();
        group.focal_ranges = Arc::default();
        group.input_monitoring = InputMonitoring::Auto;
        group.soloed = false;
        group.solo_locked = false;
        group.group_device_automation.clear();
        Ok(inside)
    }

    /// Console clips, scene lanes and inputs follow the notes; outputs stay.
    fn move_track_references(&mut self, from: TrackId, to: TrackId) {
        for cell in &mut self.session.cells {
            if cell.track == from {
                cell.track = to;
            }
        }
        for scene in &mut self.session.scenes {
            if let Some(timeline) = &mut scene.timeline
                && timeline.lanes.contains_key(&from)
            {
                let lanes = &mut Arc::make_mut(timeline).lanes;
                if let Some(content) = lanes.remove(&from) {
                    lanes.insert(to, content);
                }
            }
        }
        for feed in &mut self.audio_feeds {
            feed.redirect(from, to);
        }
        for route in &mut self.midi_routes {
            route.redirect(from, to);
        }
    }

    fn has_content(&self, track: &Track) -> bool {
        !track.clips().is_empty()
            || !track.midi_clips().is_empty()
            || self
                .session_cells()
                .iter()
                .any(|cell| cell.track() == track.id())
            || self.session.scenes.iter().any(|scene| {
                scene
                    .timeline()
                    .is_some_and(|timeline| timeline.lanes.contains_key(&track.id()))
            })
    }

    fn carries_audio(&self, track: &Track) -> bool {
        let id = track.id();
        let owner = DeviceOutputDestination::Track(id);
        !track.clips().is_empty()
            || track.is_frozen()
            || self.session_cells().iter().any(|cell| {
                cell.track() == id && matches!(cell.content(), SessionCellContent::Audio(_))
            })
            || self.session.scenes.iter().any(|scene| {
                scene
                    .timeline()
                    .and_then(|timeline| timeline.lanes.get(&id))
                    .is_some_and(|content| !content.audio_clips().is_empty())
            })
            || self
                .audio_feeds()
                .iter()
                .any(|feed| feed.destination() == id)
            || self
                .device_output_routes()
                .iter()
                .any(|route| route.destination == owner)
            || self
                .tracks()
                .iter()
                .any(|other| other.output_destination() == TrackOutputDestination::Track(id))
    }

    fn enclosing_groups(&self, track: TrackId) -> Vec<TrackId> {
        let mut groups = Vec::new();
        let mut parent = self.track(track).and_then(|track| track.parent_group);
        while let Some(id) = parent.filter(|_| groups.len() < crate::track_groups::MAX_GROUP_DEPTH)
        {
            groups.push(id);
            parent = self.track(id).and_then(|track| track.parent_group);
        }
        groups
    }

    fn track_index(&self, id: TrackId) -> Result<usize, Invalid> {
        self.tracks
            .iter()
            .position(|track| track.id() == id)
            .ok_or(Invalid("track no longer exists"))
    }
}

#[cfg(test)]
#[path = "shared_source_groups_tests.rs"]
mod tests;
