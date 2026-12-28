//! Instruments on group tracks, played by the MIDI tracks inside.
//!
//! A group owns its instrument as an ordinary retained source: the group is the
//! audio receiver and never contributes notes of its own. Tracks inside without
//! an instrument are bound to the nearest enclosing group that has one. Those
//! bindings are derived: [`Project::sync_group_instruments`] refreshes them
//! inside every edit transaction, before validation and history.
use crate::{Invalid, Project, SessionCellContent, SourceId, Track, TrackId};
use std::collections::BTreeSet;

impl Project {
    /// The group whose instrument this track plays, if the track has none of its own.
    pub fn group_instrument_owner(&self, track: TrackId) -> Option<TrackId> {
        let track = self.track(track).filter(|track| !track.is_group())?;
        let receiver = self.native_source(track.source_id()?)?.receiver()?;
        self.track(receiver)
            .is_some_and(Track::is_group)
            .then_some(receiver)
    }

    /// Whether the track holds an instrument itself, not through a group.
    pub fn has_own_instrument(&self, track: &Track) -> bool {
        track.instrument().is_some() && self.group_instrument_owner(track.id()).is_none()
    }

    /// The instrument in the track's own slot. A slot that only plays a group's
    /// instrument is free.
    pub fn own_instrument(&self, track: TrackId) -> Option<&crate::Device> {
        let track = self.track(track)?;
        track
            .instrument()
            .filter(|_| self.has_own_instrument(track))
    }

    /// The track's device order without an instrument borrowed from a group.
    pub fn own_device_chain<'a>(
        &self,
        track: &'a Track,
    ) -> impl Iterator<Item = crate::TrackDeviceRef<'a>> + use<'a> {
        let borrowed = !self.has_own_instrument(track);
        track.ordered_device_chain().filter(move |device| {
            !(borrowed && matches!(device, crate::TrackDeviceRef::Instrument(_)))
        })
    }

    /// Tracks currently playing the instrument on `group`, in track order.
    pub fn group_instrument_players(&self, group: TrackId) -> impl Iterator<Item = &Track> {
        let source = self
            .track(group)
            .filter(|track| track.is_group())
            .and_then(Track::source_id);
        self.tracks().iter().filter(move |track| {
            source.is_some() && !track.is_group() && track.source_id() == source
        })
    }

    /// Drop derived bindings before `group` loses or gives away its instrument,
    /// so the tracks inside do not keep playing a source they no longer reach.
    pub(crate) fn release_group_instrument(&mut self, group: TrackId) {
        let players: Vec<_> = self
            .group_instrument_players(group)
            .map(Track::id)
            .collect();
        for track in &mut self.tracks {
            if players.contains(&track.id) {
                track.instrument = None;
                track.instrument_position = None;
            }
        }
    }

    /// Free a track's slot for an instrument of its own.
    pub(crate) fn release_borrowed_instrument(&mut self, track: TrackId) -> Result<(), Invalid> {
        if self.group_instrument_owner(track).is_some() {
            let track = self.track_mut(track)?;
            track.instrument = None;
            track.instrument_position = None;
        }
        Ok(())
    }

    /// Bind every eligible track to the nearest enclosing group instrument.
    pub(crate) fn sync_group_instruments(&mut self) -> Result<(), Invalid> {
        if !self
            .tracks
            .iter()
            .any(|track| track.is_group() && track.instrument.is_some())
        {
            return Ok(());
        }
        let audio_only = self.audio_only_tracks();
        for index in 0..self.tracks.len() {
            let track = &self.tracks[index];
            if track.is_group() {
                if track.instrument.is_some() && !track.retained_source_path {
                    self.tracks[index].retained_source_path = true;
                }
                continue;
            }
            let borrowed = self.group_instrument_owner(track.id).is_some();
            if track.instrument.is_some() && !borrowed {
                continue;
            }
            let wanted = if audio_only.contains(&track.id) {
                None
            } else {
                self.enclosing_group_source(track.parent_group)?
            };
            if track.source_id() == wanted {
                continue;
            }
            let binding = wanted
                .map(|source| {
                    self.native_source(source)
                        .ok_or(Invalid("group instrument no longer exists"))?
                        .binding()
                })
                .transpose()?;
            let track = &mut self.tracks[index];
            track.instrument_position = binding.as_ref().map(|_| 0);
            track.instrument = binding;
        }
        Ok(())
    }

    pub(crate) fn enclosing_group_source(
        &self,
        mut parent: Option<TrackId>,
    ) -> Result<Option<SourceId>, Invalid> {
        for _ in 0..crate::track_groups::MAX_GROUP_DEPTH {
            let Some(id) = parent else { return Ok(None) };
            let group = self.track(id).ok_or(Invalid("parent group is missing"))?;
            if let Some(source) = group.source_id() {
                return Ok(Some(source));
            }
            parent = group.parent_group;
        }
        Ok(None)
    }

    /// Tracks that hold or record audio and have no MIDI keep recording audio
    /// and never play a group's instrument.
    fn audio_only_tracks(&self) -> BTreeSet<TrackId> {
        let mut audio: BTreeSet<_> = self
            .audio_feeds()
            .iter()
            .map(|feed| feed.destination())
            .collect();
        let mut midi = BTreeSet::new();
        for track in self.tracks() {
            if !track.clips().is_empty() {
                audio.insert(track.id());
            }
            if !track.midi_clips().is_empty() {
                midi.insert(track.id());
            }
        }
        for cell in self.session_cells() {
            match cell.content() {
                SessionCellContent::Audio(_) => audio.insert(cell.track()),
                SessionCellContent::Midi(_) => midi.insert(cell.track()),
                SessionCellContent::Stop => false,
            };
        }
        audio.retain(|track| !midi.contains(track));
        audio
    }
}

#[cfg(test)]
#[path = "group_instruments_tests.rs"]
mod tests;
