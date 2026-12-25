//! Group instruments in isolated bounce projects.
//!
//! Tracks that play an enclosing group's instrument need that instrument in
//! their print, but not the group's effects or mixer: the printed audio lands
//! inside the group and passes through those live. The isolated project
//! therefore keeps the group as a neutral row that holds only its instrument.
use hex_project::{Project, Snapshot, TrackContentSnapshot, TrackId};
use std::collections::BTreeSet;

pub(super) struct InstrumentGroups {
    groups: BTreeSet<u64>,
    /// Printed tracks that play an instrument from `groups`.
    players: BTreeSet<u64>,
}

impl InstrumentGroups {
    /// Groups outside `printed` whose instruments the printed tracks play.
    pub(super) fn outside(project: &Project, printed: &BTreeSet<TrackId>) -> Self {
        let (players, groups) = printed
            .iter()
            .filter_map(|&track| Some((track, project.group_instrument_owner(track)?)))
            .filter(|(_, group)| !printed.contains(group))
            .map(|(track, group)| (track.value(), group.value()))
            .unzip();
        Self { groups, players }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub(super) fn keeps(&self, track: u64) -> bool {
        self.groups.contains(&track)
    }

    pub(super) fn is_player(&self, track: u64) -> bool {
        self.players.contains(&track)
    }

    /// Reduce every kept group to its instrument, and stop other tracks from
    /// sending it notes. Call once all other projections are done.
    pub(super) fn neutralize(&self, snapshot: &mut Snapshot) {
        if self.is_empty() {
            return;
        }
        let instruments: BTreeSet<u64> = snapshot
            .tracks
            .iter()
            .filter(|track| self.keeps(track.id))
            .filter_map(|track| Some(track.instrument.as_ref()?.id))
            .collect();
        for track in &mut snapshot.tracks {
            if self.keeps(track.id) {
                track.parent_group = None;
                track.devices.clear();
                track.instrument_position = track.instrument.as_ref().map(|_| 0);
                track.group_output_mutes.clear();
                track.gain = 1.0;
                track.balance = 0.0;
                track.muted = false;
                track.soloed = false;
                track.gain_envelope.clear();
                track.gain_touch_spans.clear();
                track.sends.clear();
            } else if !self.is_player(track.id)
                && track
                    .instrument
                    .as_ref()
                    .is_some_and(|instrument| instruments.contains(&instrument.id))
            {
                track.instrument = None;
                track.instrument_position = None;
                if let TrackContentSnapshot::Hybrid { midi_clips, .. } = &mut track.content {
                    midi_clips.clear();
                }
            }
        }
        snapshot.track_io.retain(|entry| !self.keeps(entry.track));
        snapshot
            .track_focal_ranges
            .retain(|entry| !self.keeps(entry.track));
        snapshot
            .mixer_automation
            .retain(|entry| !self.keeps(entry.track));
        // Its effects are gone, so routes into or out of them are too.
        let processors: BTreeSet<u64> = snapshot
            .tracks
            .iter()
            .flat_map(|track| track.devices.iter().chain(track.instrument.iter()))
            .map(|device| device.id)
            .collect();
        snapshot
            .sidechains
            .retain(|route| processors.contains(&route.device));
        snapshot
            .device_output_routes
            .retain(|route| processors.contains(&route.device));
    }
}
